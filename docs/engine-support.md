# Engine support

This document follows the main rule in `AGENTS.md`: every DBine feature has
to be available in every engine. It lists the exceptions, with their reason,
and the verification status of each engine. When a feature is added, its
section is added too.

## Structure, design and database operations

This section covers several features that share the same contract: the designer (new table, collection, index or key), DDL in the engine's language, the structure with foreign keys and indexes (for the ER diagram and the generator), templates for other objects, creating and dropping databases, and insert scripts (to copy, import and dump data).

Three features depend only on the app, not on each engine, so they work in all of them:

- **copying results** in 10 formats;
- **revealing a tab** in the explorer (double click) and **"Go to database"**;
- **import**: files are read in the app and each engine receives its own insert script.

**Tested end to end in the app:**

- **SQLite:**
  - structure with a foreign key and diagram;
  - full script (tables, trigger, view and 20,500 rows) restored into another database, with the same counts and totals;
  - CSV and Excel import of 20,000 rows;
  - designer that creates a table;
  - reveal the tab and "Go to database".
- **SQL Server 2022:**
  - create and drop databases;
  - DDL with identity, comments, a filtered index and a foreign key with CASCADE;
  - copy of the database with data, whose structure came out identical;
  - the identity keeps working after the load (`IDENTITY_INSERT`).
- **PostgreSQL 16:** copy with data and a view; sequences end up after the loaded values and the structure is identical.

### Structure reads and other sessions' open DDL

On SQL Server and Azure SQL, the explorer's structure reads (the object list, schemas, columns, definitions and the whole schema behind completion and diagrams) don't wait for another session's open transaction that creates or alters objects, such as an ETL or a deployment script. Before, they waited on its schema locks until the 60 s limit cut them (issue #123). Each of those reads runs under READ UNCOMMITTED for that query only; the session keeps its own isolation level. They also look objects up by name in the catalog views: `OBJECT_ID()` and `sys.sequences` wait for such a lock even under READ UNCOMMITTED. They can show an object that transaction created and hasn't committed yet. Opening the source of the very object that transaction is altering still waits for it, since that text is changing. Babelfish's catalogs are PostgreSQL's, which don't wait, and Fabric runs snapshot isolation only, so both read as before.

### Definitions the source login can't read

When the catalog returns a CHECK, a column default or a computed column's expression without its text, the structure reader leaves it out and says so in the table's warnings. Migrations, the script generator and schema sync show those warnings and never write `CHECK ()` or an empty `DEFAULT`; a sync doesn't drop a target CHECK when the other side has unreadable definitions. Every DDL renderer also skips a CHECK or default that comes empty.

| Engine | When it happens | What DBine does |
|---|---|---|
| SQL Server, Azure SQL, Fabric, Babelfish | The login has SELECT but not `VIEW DEFINITION`: `sys.check_constraints.definition`, `sys.computed_columns.definition` and the default's text come back NULL. | Warning per object with the reason and the `GRANT VIEW DEFINITION TO [user]` that fixes it; a computed column stays as a plain column of its type. Cloning a database needs the full catalog (VIEW DEFINITION and SELECT on `sys.sql_expression_dependencies`) and says so when it's missing. Tested against SQL Server 2022 with a limited login. |
| Sybase ASE, other ODBC engines that read CHECK text from `syscomments` | Text hidden with `sp_hidetext` or not visible. | Warning per CHECK; nothing empty is written. |
| PostgreSQL family, MySQL family, Oracle, Db2, Firebird, SQLite, HANA, DuckDB and the others | The catalog shows a table's constraints and defaults with their text to anyone who can see the table (or hides the whole row), so a definition never comes back empty. | Nothing to warn about; the renderers' empty-definition guard still applies. |

### By engine

| Engine | Designer creates | Structure (foreign keys and indexes) | Create/drop database | Notes |
|---|---|---|---|---|
| SQL Server | table | yes | yes | Comments as `MS_Description`; `IDENTITY_INSERT` when dumping data. DEFAULT constraint names are not preserved. |
| PostgreSQL, TimescaleDB, YugabyteDB, KingbaseES | table | yes | yes | Sequences resynchronized after the data. |
| CockroachDB | table | yes | yes | `unique_rowid()` stays as the default value. |
| Redshift | table | yes (informational) | yes | DISTSTYLE/DISTKEY/SORTKEY options; no indexes. |
| Greenplum | table | no foreign keys | yes | DISTRIBUTED BY. |
| Denodo | — | no foreign keys | no | It is a virtual layer: no designer and no DDL. |
| MySQL, MariaDB, TiDB, OceanBase | table | yes | yes | Functional indexes are omitted. |
| SingleStore, StarRocks, Doris, Databend, GreptimeDB | table | no foreign keys | yes | StarRocks and Doris have key model, distribution and buckets. |
| Manticore | table | no foreign keys | no | — |
| SQLite | table | yes | no | A database is a file; foreign keys come back unnamed. |
| Oracle | table | yes | yes (as schema/user, 18c+) | Identity relocated after the data. When copying data to Oracle, an empty text or binary in a column that is not CLOB/BLOB stops the load: Oracle would store it as NULL. Time zone regions (`America/Argentina/Buenos_Aires`) and extended JSON scalars are only preserved from Oracle to Oracle; to other engines they travel as an offset (the same instant) and as standard JSON. Dates before year 1 travel as text with ` BC`. |
| Firebird (`firebird`) | table | yes | yes (via API) | Scripts carry the base type, not the domain. |
| SAP HANA | table | yes | yes (as schema) | — |
| Aurora DSQL | table | no foreign keys | no | A single database. |
| Cloud Spanner | table (with interleaving) | yes | yes (admin API) | The descending order of the primary key is not read back. |
| DuckDB | table | yes (ART indexes) | yes (ATTACH/DETACH of files) | Autoincrement with sequences; foreign keys go inside the CREATE TABLE. The library is downloaded on the first connection (13 to 41 MB depending on the platform). |
| ClickHouse, Timeplus | table / stream | skip indexes; no foreign keys | yes in ClickHouse | ENGINE, ORDER BY, PARTITION BY, TTL and codecs; Timeplus with stream modes. |
| Trino, Presto, Starburst | table | no foreign keys or indexes | no (catalogs are configured on the server) | `WITH` properties are not read back. Starburst untested. |
| Athena | table (Iceberg or external) | no foreign keys or indexes | yes | Unit tests only. |
| BigQuery | table | yes (NOT ENFORCED keys) | yes (datasets) | No indexes or autoincrement. |
| Snowflake | table | yes | yes | Transient tables and clustering key. |
| Databricks | table (Delta) | yes | yes (catalogs) | No indexes; liquid clustering is not read back. Sign-in with a personal access token, an OAuth service principal (M2M) or the user's browser sign-in (OAuth U2M: the workspace's `/oidc/v1/authorize` with PKCE, client `databricks-cli`, redirect `http://localhost:8020`, so the organization's SSO and MFA apply). A query asks the server for the rows it shows (`row_limit`), so past that limit the total isn't known. A result still over the API's inline 25 MiB, or one that goes to an export or a chart, comes by `EXTERNAL_LINKS` from the workspace's cloud storage; where that's disabled or unreachable, results up to 25 MiB still work and larger ones say so. |
| Phoenix | table | no foreign keys | no | Salting, column families, and local and global indexes. |
| ksqlDB | stream / table | — | no | Windows of windowed tables are not read back. |
| IoTDB | device | — | yes | Encoding and compression per measurement. |
| InfluxDB 1 / 2 / 3 | — | measurements, tags and fields | yes (databases or buckets) | Measurements are created when data is written: no designer and no INSERT. |
| MongoDB | collection (with `$jsonSchema` validator) | indexes; no foreign keys | yes | Capped collections, time series, clustered collections and TTL. |
| CouchDB | — (schemaless) | Mango indexes | yes | Views and indexes come from templates. |
| Cosmos DB | container | unique keys and composite indexes | yes | Extension: `CREATE CONTAINER` / `DROP CONTAINER`, `ALTER CONTAINER "c" { … }` (indexing policy, TTLs, computed properties, geospatial, full-text and change feed policies, throughput; `null` removes a key; the partition key, unique keys, conflict resolution and vector embeddings can't change) and `ALTER DATABASE "db" { "throughput": n }` (or `"autoscaleMaxThroughput"`). |
| DynamoDB | table (keys, GSI and LSI) | indexes; no foreign keys | no (there are no databases) | Extension: `CREATE TABLE {json}`, `CREATE INDEX`, `DROP`, and `ALTER TABLE "t" { … }` (billing mode, throughput, table class, deletion protection, stream, encryption, TTL, point-in-time recovery, Contributor Insights; one kind of change per API call, each waited for). |
| Elasticsearch, OpenSearch | index (mappings) | mapping fields | no (there are no databases) | Insertion through `_bulk`. |
| Solr | collection / core | fields | no | Extension: `PUT` / `DELETE /solr/<name>`. In standalone mode, cores share the configset. |
| Qdrant | collection (named, sparse and multi-vectors, payload indexes, settings) | vector and payload indexes; no foreign keys | no (there are no databases) | `PUT /collections/<name>` in the console. Qdrant has no payload schema: payload fields are only mentioned in a comment, and only their indexes are created. No unique or partial indexes: they are made plain and the script says so. |
| Chroma | collection (embedding, per-key inverted indexes, metadata, embedding function) | vector index (HNSW; space `cosine`, `l2` or `ip`); no foreign keys, no other indexes | yes: the tenant's Chroma databases | `POST /collections` in the console. Chroma declares no metadata keys: they are only mentioned in a comment. Every metadata key already has an inverted index, which only the schema's `inverted_index` option turns off when the collection is made. No unique indexes. A collection without an index row gets `l2`, and the script says so. What only Chroma Cloud had (shutting down) is neither offered nor written: a SPANN index (an existing Chroma Cloud collection's, in a clone or a migration) is made HNSW with its space, and a sparse vector column is left out, both said in the script. |
| Pinecone | index: of vectors (one dense and one sparse vector) or, on API 2026-07, of documents with declared fields; serverless, pod or BYOC | the metadata fields indexed for filtering; no foreign keys | yes: namespaces (serverless) | `POST /indexes` in the console. The designer takes the deployment (cloud, region, environment, pods, replicas, shards, deletion protection, tags, read capacity, embedding model). Metadata has no schema: its fields are only mentioned in a comment, and only the ones indexed for filtering are created. |
| LanceDB | table (Arrow columns, vectors as `FLOAT[n]`, `FLOAT16[n]`, `DOUBLE[n]` or `UTINYINT[n]`, the unenforced primary key) | vector, scalar and full-text indexes; no foreign keys, defaults, comments or unique indexes | yes: namespaces (`default` is the root; the levels of a nested one are joined with `/`) | LanceDB SQL in the console. A new column can't be NOT NULL, and an existing one can't become NOT NULL. The key is one column and can't change once set. |
| Faiss | index (`id`, `vector(n)` or `bit(n)`, the fields of its sidecar file) | the index class is the index (Flat, HNSW, IVF, PQ, SQ); no foreign keys, defaults, comments or other indexes | no databases: the connection is a folder, and another folder is another connection | `create {"factory", "d", "metric"}` in the console. The key is the Faiss id, an integer. |
| Milvus | collection (typed fields, vectors, primary key, partition and clustering keys, analyzers and BM25 functions, dynamic field, TTL, `mmap`) | scalar and vector indexes; no foreign keys | yes: databases are created and dropped from DBine | `POST /v2/vectordb/collections/create` and `indexes/create` in the console. A vector with no index gets AUTOINDEX with L2, because Milvus loads no collection with an unindexed vector; unique and partial indexes are made plain and the script says so. |
| Ahnlich | store (the key's vector with its dimension; fields typed `string`, `image` or `audio`) | predicate indexes and the `kdtree` and `hnsw` indexes of the key; no foreign keys | no (there are no databases) | `CREATESTORE` in the console. Ahnlich keeps no schema for a store's fields: they are only mentioned in a comment. No unique or partial indexes: they are made plain and the script says so. Schemas are made with their first store. |
| Ahnlich AI | store (a key of text, image or audio that the store's model embeds; the query and index models, whether it keeps the original, and the algorithm indexes are options) | predicate indexes; the algorithm indexes are an option of the store; no foreign keys | no (there are no databases) | `CREATESTORE … QUERYMODEL … INDEXMODEL …` in the console. Its fields have no schema either. |
| HelixDB | node label and edge label (HelixDB 2) | vector indexes (cosine, `l2`, `l1`), equality (also unique), range (with a direction), text and tenant indexes, each one request; edge labels get `$from` and `$to` as foreign keys to `$id` when they always join the same two node labels | no (one graph per server, shown as `default`) | A native query (`POST /v2/query`) in the console. A vector without an index gets a Euclidean one. An index build runs on its own. |
| Weaviate | collection (properties with their types, default and named vectors, vector and inverted indexes, multi-tenancy, settings) | vector indexes and each property's inverted indexes; cross-references are foreign keys to the target's `id` | no (there are no databases) | `POST /v1/schema` in the console. A collection's name starts with a capital letter and a property's with a lower-case one. `id` is always there and is never created. A vector without an index row gets Weaviate's defaults (HNSW, cosine) and the script says so; unique and partial indexes are made plain, and the script says so. |
| Redis, Valkey, Dragonfly | key (type, values, TTL) | — (keys are not tables) | no | Databases are a fixed numbered set. |
| Cassandra, ScyllaDB | table (partition and clustering) | indexes; no foreign keys | yes (keyspaces) | Materialized views and UDFs have to be enabled in cassandra.yaml. |
| ODBC (39 presets) | table | yes in most | depends on the preset | Only the generic preset was tested against a server (SQL Server via ODBC). NetSuite has no designer. |
| AlloyDB, Cloud SQL and Aurora PostgreSQL, EDB, Fujitsu | table | yes | yes | Same as PostgreSQL. Managed ones come with TLS and accept a CA certificate. |
| openGauss | table | yes | yes | No identity columns (they go as `serial`). Only accepts MD5 passwords: tokio-postgres implements neither SHA-256 nor SM3. |
| Cloudberry, Greengage | table | no foreign keys | yes | DISTRIBUTED BY, like Greenplum. |
| Materialize, RisingWave | table | no foreign keys | yes | No identity; Materialize without PRIMARY KEY. |
| CrateDB | table (shards and replicas) | no foreign keys or indexes | no | No COMMENT. |
| Yellowbrick, H2 (`-pg` mode) | table | yes | yes in Yellowbrick | H2 without TLS. |
| Aurora MySQL, Cloud SQL para MySQL | table | yes | yes | Same as MySQL, with TLS and CA certificate. Cloud SQL without client certificates: use the Cloud SQL Auth Proxy. |
| VeloDB | table | no foreign keys | yes | Same as Doris. |
| Azure SQL Database | table | yes | yes | SQL login or Microsoft Entra ID. |
| Fabric Warehouse | table | `NOT ENFORCED` keys, no indexes | no | Entra ID only; warehouses are created in the portal; no triggers. |
| Babelfish | table | yes | yes | T-SQL on top of PostgreSQL. |
| Oracle Autonomous | table | yes | as Oracle | Wallet with `ewallet.pem` or TLS string; `cwallet.sso` and `.p12` not supported. |
| Archivos CSV / Parquet / JSON | — (each file is a view) | — | no | Through DuckDB; not Excel (it needs an extension that is not bundled). |
| libSQL / Turso | table | yes | no (platform API) | No cancellation: Hrana HTTP has no cancel request. |
| Azure Databricks | table (Delta) | yes | yes (catalogs) | Same as Databricks, including the browser sign-in (the workspace hands it to Microsoft Entra ID, with SSO and MFA), plus a pasted Entra ID token or an Entra ID service principal. |
| Apache Calcite Avatica | — | — | no | No designer, DDL, definitions or monitor: they depend on the database behind the server. |
| FerretDB | collection | indexes | yes | No cancellation (`killOp` does not exist in FerretDB 2). |
| Amazon DocumentDB | collection | indexes | yes | TLS with the AWS bundle; `retryWrites` disabled. |
| Amazon Keyspaces | table | — | yes | No materialized views, indexes, UDFs or compaction options. Service-specific credentials: the CQL client has no SigV4. |
| Open Distro | index | mapping fields | no | No data streams or `flat_object`. |
| TimechoDB | device | — | yes | Same as IoTDB. |
| Neo4j, Memgraph | index / constraint | indexes and constraints | yes in Neo4j Enterprise | Cypher. Neo4j Community cannot create databases. |
| Amazon Neptune | — | — | no | openCypher over HTTPS; the engine has no indexes, constraints or user databases. |
| OrientDB | class (vertex, edge or document) | indexes; LINK as foreign key | yes | Gremlin only with the `-tp3` images. |
| Couchbase | collection (primary index and indexes) | indexes; no foreign keys | yes (buckets) | `bucket.scope` schema; `maxTTL` only in Enterprise. |
| TDengine | table / supertable (tags) | no foreign keys or indexes | yes | Views only in Enterprise. |
| Apache Drill | — (CREATE TABLE AS only) | no foreign keys or indexes | no (plugin workspaces) | No INSERT: there is no insert script. |
| Dremio | Iceberg table (PARTITION BY, LOCALSORT) | no foreign keys or indexes | yes (spaces) | Does not preserve NOT NULL. |
| etcd | key (value and TTL) | — | no (a single keyspace) | etcdctl commands; `watch`, `lock` and `elect` are rejected. |
| Arrow Flight SQL | — | depends on the engine | no | Generic (GizmoSQL, Dremio, InfluxDB 3, Doris). No "trust the certificate": tonic does not allow it. |
| Power BI (semantic models) | — (a model is read, not designed) | tables and columns, and relationships as foreign keys | no create; **Delete database** deletes the model | A database is a semantic model. Reads go through `INFO` functions, the Fabric definition API or `COLUMNSTATISTICS()` depending on the account; see [Power BI](#power-bi-semantic-models). |

## Result export

Supported in **all engines**, with no exceptions.

**Formats:** JSON, JSON Lines/NDJSON, SQL (INSERT), CSV, semicolon-separated
CSV, CSV for Excel (UTF-8 with BOM, `;` and CRLF), TSV, Excel (.xlsx) and XML.

**Where:**
- **"Export" menu** of each result: writes the loaded rows right away. A
  result cut by the maximum rows is exported whole instead, as "all rows"
  does.
- **Run on several databases:** "all rows" runs the code again on each
  database, one after the other, into one file (the merged grid with its
  `base` column); see
  [multi-database-queries.md](multi-database-queries.md#exporting-the-results).
- **Advanced export (⌘E):** adds the options of each format and the
  **all rows** option, which re-runs the query and writes the file as rows
  arrive. On a table, "all" means the whole table.

**How "all rows" works:**
- All drivers deliver their rows through `QueryOutcome::push_row`, and the
  export plugs a destination (`RowSink`) in there, with no changes to the
  drivers. Drivers that build a local result use `out.fork()` / `out.merge()`.
- The re-run happens in a **read-only session**, so an export never writes
  to the database.
- It can be cancelled, and the half-written file is deleted.
- Measured: 3 million rows from PostgreSQL, a 218 MB CSV, with no growth in
  the app's memory.

**Limitations:**
- Excel allows up to 1,048,576 rows per sheet; for more, CSV is better.
- In Elasticsearch/OpenSearch, "all rows" of an index is limited by the
  server's `index.max_result_window` (10,000 by default).
- In Power BI, a result that `executeQueries` cuts (100,000 rows, 1,000,000
  values or 15 MB) makes "all rows" fail instead of writing a partial file;
  a model that answers through `executeDaxQueries` has no fixed cap (the
  export sends its own row limit).

## Result charts

Supported in **all engines**, with no exceptions: charts work on the results
grid, which has the same format in all drivers. Each result has a
"Table | Chart" selector.

Chart types: bars, horizontal bars, stacked bars, lines, area, pie and
scatter. In addition, "Split by" builds one series per value of a column, and
there are aggregations (sum, average, count, minimum, maximum) and export to
PNG.

### Chart aggregation over the whole result

A chart can be computed over every row of its query, not just the rows the
grid or the notebook cell fetched (`chart_aggregate`, `dbine_driver::aggregate`).
Works in **all engines**: grouped charts (bars, lines, areas, pie) are
aggregated on the server where the engine can, and in DBine everywhere
else; histograms and box plots are always computed in DBine.

- **Server**: `Driver::aggregate_query` wraps the query (one `SELECT` or
  `WITH`) in `SELECT x, [split], COUNT(*), <agg>(col)… FROM (<query>) q
  GROUP BY … ORDER BY … <limit max_groups + 1>`, with the dialect's quotes,
  row limit and subquery rules. Only the groups come back. If the server
  rejects the grouped statement (a column type that can't be grouped, a
  construct a derived table refuses), DBine falls back to the client path.
- **Client (in DBine)**: the query runs again and its rows stream through
  the aggregator, up to 1,000,000 rows (`rows_capped` beyond that).

Both paths run on a read-only session of their own: `run_read_only` where
the engine enforces reads (PostgreSQL, MySQL, SQLite, libSQL); elsewhere,
`execute` only after the read-only guard finds no write in the query nor in
the generated statement (SQL and CQL), or in the driver's read-only mode
(other languages). Not exposed to MCP or the AI assistant.

| Engine | Grouped charts | Reason |
|---|---|---|
| PostgreSQL and variants, DSQL, SQLite, libSQL, DuckDB, Trino, Presto, Athena, SAP HANA, Flight SQL, Dremio, Snowflake, Phoenix, InfluxDB 3 | server: `"…"`, `LIMIT n`, `AS q` (contract default) | tested live on PostgreSQL, SQLite and DuckDB; the rest by unit tests of the shared builder |
| MySQL and variants, ClickHouse, BigQuery, Databricks, Spanner, Drill | server: `` `…` ``, `LIMIT n` (contract default); on ClickHouse, BigQuery and Spanner a backslash in a name is escaped too (it escapes inside backticks there) | tested live on MySQL and ClickHouse |
| SQL Server, Azure SQL, Fabric, Babelfish | server: `SELECT TOP n`, `[…]`, `AVG(x * 1.0E0)` and `SUM(x * 1.0E0)` (T-SQL keeps the average and the sum of integers as integers: truncated, or overflowing past 2^31); the query's own `ORDER BY` is dropped unless it has `TOP` / `OFFSET` | tested live on SQL Server. A query starting with `WITH` is aggregated in DBine: T-SQL can't nest a CTE in a derived table |
| Oracle | server: `FETCH FIRST n ROWS ONLY`, no `AS` before the alias | tested live |
| Firebird | server, its own: `SELECT FIRST n` (2.x has no `FETCH FIRST`), average and sum in floating point | unit tests (no container running) |
| ODBC presets | server, its own: the preset's quotes and row limit; T-SQL-like engines (Sybase ASE, SQL Anywhere), Teradata, Access and dBase without `ORDER BY` / `WITH` in the derived table; the T-SQL-like engines, DB2 and Teradata with the average and the sum in floating point (their sum of integers is an integer that overflows) | unit tests per preset (no container). The generic ODBC preset (quotes and limit depend on the ODBC driver) and NetSuite aggregate in DBine |
| OrientDB, TDengine | in DBine | their SQL subqueries and grouping differ from standard SQL; not verified against a server |
| Cosmos DB, Couchbase (N1QL), DynamoDB (PartiQL), ksqlDB, InfluxDB 1 (InfluxQL), IoTDB | in DBine | their queries aren't plain SQL over rows (`c`, `d.*`, push queries, series paths) |
| Cassandra, ScyllaDB, Keyspaces | in DBine | CQL has no subqueries |
| KDB+ | server, its own: `n sublist keys xasc 0!select … by … from 0!(query)`; `count` of a column counts non-null cells, sum / avg / min / max skip nulls | tested live (`tests/live.rs`), through `reval`. Several statements, system commands and columns q-sql can't name are aggregated in DBine |
| Power BI | server, its own: `GROUPBY` over the query as a `VAR`, with `SUMX(CURRENTGROUP(), …)` for the measures, `TOPN` over the groups and `ORDER BY`; a query with several `EVALUATE`s or a `START AT` is aggregated in DBine | unit tests with fixtures; `GROUPBY` over extension columns is still to be checked against a tenant. The chart is exact even when the raw result passes `executeQueries`' cap |
| HelixDB | in DBine | Cypher has no subqueries to wrap a query in, and a native query can't be wrapped; the chart is built from the loaded rows |
| MongoDB and variants, Elasticsearch, OpenSearch, Solr, Qdrant, Chroma, Milvus, CouchDB, Neo4j, Memgraph, Neptune, InfluxDB 2 (Flux), Redis and variants, etcd | in DBine | not SQL; tested live on MongoDB and Redis |

Live tests: `src-tauri/src/commands/chart_live_tests.rs` (SQLite always; the
others with `--ignored`): the server's numbers match a hand-written
`GROUP BY` (MongoDB: `$group`), and the client path gives the same numbers.

## Result pivot table

The "Tabla dinámica" view (next to table, JSON, chart and map) groups the
**whole result** by row fields and column fields, with count, sum, average,
minimum and maximum values, totals per row and column, an optional colour
scale and export to CSV and XLSX (`pivot_aggregate`, see
[api-commands.md](api-commands.md#pivot-table-over-the-whole-result-pivot_aggregate)).
Works in **all engines**: the result grid has the same format in every driver.
Where its numbers come from:

- **The loaded rows** when they are the whole result (nothing runs again).
- **Server**: the same grouped statement as the charts', with every field as a
  grouping key: key 0 is `x`, key 1 `split`, the rest `AggregateSpec::more`
  (`dbine_g2`, `dbine_g3`…). Only the groups come back.
- **Client (in DBine)**: the query runs again and its rows stream through the
  aggregator, up to 1,000,000 rows (`rows_capped` beyond that).
- **DuckDB**: a notebook's DataFrame SQL cell is grouped on its tab's DuckDB
  session, over the tables its last run read.
- A cut result that nothing can read again (no run to repeat) shows the
  loaded rows, marked partial.

On a connection, the query runs again only when the user presses
"Calcular"; a DataFrame SQL cell's runs on its own. An average is asked as a
sum and a count and divided in DBine, so the totals and the "Otros" column
merge exactly. Limits: 8 fields between rows and columns, 8 values, 100,000
groups (past it the last row read is dropped and the totals cover what is
shown), 2,000 column values (the rest go together in one "Otros" column).

A driver host published before this release (a plugin host, or an Enterprise
connection's Bastion) groups by at most two fields and 10,000 groups on the
server: DBine probes the statement it builds (text only) and, with three or
more fields, groups in DBine instead until the driver is updated. Enterprise
connections follow their Bastion's version.

| Engine | Pivot table | Reason |
|---|---|---|
| PostgreSQL and variants, DSQL, SQLite, libSQL, DuckDB, Trino, Presto, Athena, SAP HANA, Flight SQL, Dremio, Snowflake, Phoenix, InfluxDB 3, LanceDB | all fields on the server | the charts' shared builder (`grouped_sql`) groups by every key; tested live on PostgreSQL, SQLite and DuckDB |
| MySQL and variants, ClickHouse, BigQuery, Databricks, Spanner, Drill | all fields on the server | the shared builder with backticks; tested live on MySQL and ClickHouse |
| SQL Server, Azure SQL, Fabric, Babelfish | all fields on the server | the shared builder with `TOP n`; tested live on SQL Server. A query starting with `WITH` groups in DBine, as its charts |
| Oracle | all fields on the server | the shared builder with `FETCH FIRST`; tested live |
| Firebird, ODBC presets | all fields on the server | their own shape over the shared builder; unit tests (no container). The generic ODBC preset and NetSuite group in DBine, as their charts |
| KDB+ | all fields on the server | every key in q-sql's `by`; tested live (`tests/live.rs`). Columns q-sql can't name group in DBine |
| Power BI | all fields on the server | every key in `GROUPBY`, `TOPN` and `ORDER BY`; unit tests, and `tests/live_queries.rs` against a tenant |
| OrientDB, TDengine, Cosmos DB, Couchbase (N1QL), DynamoDB (PartiQL), ksqlDB, InfluxDB 1 (InfluxQL), IoTDB, Cassandra, ScyllaDB, Keyspaces, HelixDB, Faiss | in DBine | as their charts: their queries can't be wrapped in a `GROUP BY` |
| MongoDB and variants, Elasticsearch, OpenSearch, Solr, Qdrant, Chroma, Pinecone, Milvus, Weaviate, Ahnlich, CouchDB, Neo4j, Memgraph, Neptune, InfluxDB 2 (Flux), Redis and variants, etcd | in DBine | not SQL; tested live on MongoDB |

Live tests: `pivot_live_*` in `src-tauri/src/commands/chart_live_tests.rs`
(SQLite always; DuckDB, PostgreSQL, MySQL, SQL Server, Oracle, ClickHouse and
MongoDB with `--ignored`): three fields give the same groups as the sample's,
on the server and on the client path. KDB+'s `charts_aggregate_on_the_server`
groups by three keys too.

## Result map

The "Mapa" button in the results bar (next to table, JSON and chart) draws a
result's geometries over a base map. It shows only when the result has a
spatial column or a latitude / longitude pair (columns named `lat`,
`latitude`, `latitud`, `lon`, `lng`, `longitude`, `longitud`…; any two
columns can be picked). Points are clustered when there are more than 250,
lines and polygons are drawn, a click on a feature shows its row's values,
and "Ajustar" fits the map to the features. Up to 10,000 features are drawn,
with a notice for the rest.

The geometries are always decoded and drawn on the machine, from the cell
values (`web/src/composables/geo.ts`); no row data leaves it. The base map is
bundled and offline: Natural Earth (public domain) countries, admin-1
boundaries, coastlines, lakes and populated places, about 2 MB of TopoJSON
(0.6 MB gzipped, `web/public/basemap/`, rebuilt with
`scripts/basemap/build.sh`). Online tiles (OpenStreetMap, MapTiler, Stadia
Maps or a custom XYZ template) are off by default and are turned on in
Configuración › Mapas, after a notice that the provider sees which area is
being looked at. An API key stays on the machine (not in the state file nor
in the sync).

**Coordinate systems:** WGS 84 (4326, and the geographic systems that match
it at map scale: 4258, 4269, 4283, 4674, 5340 POSGAR 2007, 4979…) is drawn
as is, Web Mercator (3857, 900913, 102100) is converted. Other SRIDs (a
projected UTM or Gauss-Krüger system) are not reprojected: those rows are
counted in a notice. Values without an SRID are drawn when their
coordinates are degrees.

**Formats read:** WKB, EWKB and ISO WKB (Z / M dropped), MySQL's internal
format (SRID + WKB), SQL Server's geometry / geography serialization
(versions 1 and 2; arcs drawn through their points), SpatiaLite and
GeoPackage blobs, WKT and EWKT (curves included), GeoJSON (also as text, and
Elasticsearch's lower-case types and `envelope`), `{lat, lon}` objects,
`"lat,lon"` text and `[lon, lat]` arrays in columns whose type or name says
point / geo / location, Neo4j points (`{srid, x, y}`) and ClickHouse's
`Point`, `Ring`, `LineString`, `MultiLineString`, `Polygon` and
`MultiPolygon`.

Spatial values are not cut at 1 KiB like other binary: the drivers that
return them as bytes send them whole (`json_spatial_bytes` in the contract,
up to 16 MiB).

| Engine | Spatial types | How the value arrives |
|---|---|---|
| PostgreSQL + PostGIS (also Timescale, Cloudberry / Greengage, YugabyteDB, CockroachDB) | `geometry`, `geography` | Hex EWKB text, whole (the driver reads text) |
| CrateDB | `geo_point`, `geo_shape` | Through the PostgreSQL driver as text: `geo_shape` (GeoJSON) is drawn; `geo_point`'s text form is not verified yet |
| MySQL, MariaDB, TiDB, other MySQL-protocol engines | `GEOMETRY`, `POINT`, `POLYGON`… | `0x` + SRID + WKB, whole; MySQL stores longitude first also for 4326 |
| SQL Server, Azure SQL, Babelfish | `geometry`, `geography` | `0x` + SQL Server's serialization, whole; the column's type is now its UDT name (`geometry`, `geography`, `hierarchyid`) instead of `Udt`, which tells geography's latitude-first order apart |
| SQLite (SpatiaLite, GeoPackage) | blobs | `0x` + the blob, whole when the column is declared `GEOMETRY`, `POINT`… or the blob is SpatiaLite / GeoPackage |
| libSQL / Turso | blobs | Same as SQLite for SpatiaLite / GeoPackage blobs (no declared types in the protocol) |
| DuckDB (spatial) | `GEOMETRY` | `0x` + WKB, whole |
| SAP HANA | `ST_GEOMETRY`, `ST_POINT` | `0x` + WKB, whole |
| TDengine | `GEOMETRY` | `0x` + WKB, whole |
| Oracle, Autonomous Database | `SDO_GEOMETRY` | EWKT text converted on the server, whole (up to 16 MiB), typed `SDO_GEOMETRY`: the Oracle client library DBine uses doesn't decode object types, so the driver asks for `SDO_UTIL.TO_WKTGEOMETRY` (see below). Needs Spatial / Locator in the database (all editions since 12.2; not in the `slim` Free image) |
| ClickHouse | `Point`, `Ring`, `LineString`, `MultiLineString`, `Polygon`, `MultiPolygon` | Nested arrays with the type name |
| BigQuery | `GEOGRAPHY` | WKT |
| Snowflake | `GEOGRAPHY`, `GEOMETRY` | GeoJSON (the session's default output format) |
| Databricks | `GEOMETRY`, `GEOGRAPHY` | Text (WKT / EWKT) |
| Trino, Presto, Athena | `Geometry`, `SphericalGeography` | WKT text |
| MongoDB, FerretDB, Cosmos DB, Couchbase, CouchDB | GeoJSON fields (2dsphere) | GeoJSON documents as text; legacy `[lon, lat]` pairs in fields named location / coordinates / geo… |
| Elasticsearch, OpenSearch | `geo_point`, `geo_shape` | `{lat, lon}`, `"lat,lon"`, `[lon, lat]`, WKT or GeoJSON, as indexed; geohash strings are not read |
| Solr | `location`, `location_rpt` | `"lat,lon"` (fields named location / geo…) or WKT |
| Qdrant | `geo` payload index type | The payload's `{lon, lat}` object, as JSON text. Whether the map draws it was not checked: explicit pending item. |
| Milvus | `Geometry` field | The WKT text Milvus answers with; it is written as WKT without the SRID (Milvus refuses EWKT and hex WKB). Whether the map draws it was not checked: explicit pending item. |
| Neo4j, Memgraph | `Point` | `{srid, x, y}`; 4326 / 4979 drawn, cartesian points (7203, 9157) counted as another SRID |
| ODBC | Whatever the source has | SQL Server's UDTs come as hex text (no `0x`), whole; other sources as text or bytes |
| Redis, Valkey, Dragonfly | GEO sets | Not applicable: GEO members are sorted-set members whose score is a geohash, not a column; `GEOPOS` replies aren't tabular |
| Cassandra, ScyllaDB, DynamoDB, Spanner, Firebird, InfluxDB, IoTDB, ksqlDB, etcd, Phoenix, Dremio, Drill, Flight SQL, Aurora DSQL, OrientDB | None (or not exposed by the protocol) | Not applicable, except latitude / longitude columns, which work in every engine |

**Oracle `SDO_GEOMETRY`.** The pure-Rust Oracle client can't read object
types: a query with an `SDO_GEOMETRY` column fails in the client with
"unsupported database type DB_TYPE_OBJECT". The server converts the
geometries instead, on two paths:

- *Table data* ("Ver datos", sort and filters, data compare, copies): the
  browse query lists the columns and selects each `SDO_GEOMETRY` one as
  `CASE WHEN t."G".SDO_SRID IS NOT NULL THEN 'SRID=' || DECODE(t."G".SDO_SRID, 8307, 4326, t."G".SDO_SRID) || ';' END || SDO_UTIL.TO_WKTGEOMETRY(t."G") AS "G"`.
  Tables without geometries keep `SELECT *`.
- *Any other query* (one written in the editor, with joins, `SELECT *`,
  `ORDER BY`, duplicate column names): when the client reports an object
  column, the driver runs that statement again as
  `WITH "DBINE_Q" ("C1", …, "Cn") AS (<the statement>) SELECT q."C1" AS "ID", …, <the same EWKT expression on q."Cn"> AS "G" FROM "DBINE_Q" q`.
  The editor text doesn't change and the grid shows the converted result,
  with a message that names the converted columns. The alias list renames
  by position, so duplicate names don't clash, and the statement's own
  `ORDER BY` / `FETCH FIRST` stay inside. In a script, each `SELECT` is
  handled on its own. An object type that isn't a geometry
  (`SDO_POINT_TYPE`, a user type, a `VARRAY`) can't be converted: the
  statement fails with the client's error and a message that says to
  select its attributes or use `SDO_UTIL.TO_WKTGEOMETRY(column)`.

EWKT keeps the SRID; 8307 (Oracle's WGS 84) is sent as 4326 and the map
also takes 8307 and 8265 as WGS 84-like. A geometry without `SDO_SRID`
comes as plain WKT and is drawn when its numbers are degrees. The numbers
are Oracle's own decimal text of the stored `NUMBER`s, so nothing is
rounded on the way; the rectangle shorthand (etype 1003, interpretation 3)
comes as its polygon and Z is dropped by the map. Any result column that is
`SDO_UTIL.TO_WKTGEOMETRY(…)` (DBine's or written by hand, with or without
an alias) is typed `SDO_GEOMETRY` and not cut at 64 KB. Those columns are
read-only in the grid (the edit would write text into an object column):
the cell says to change it with SQL; the other columns of the row stay
editable, and the geometry is left out of an all-columns `WHERE`. A
query with object columns that the client rejects has run once on the
server before the converted run.

Tested against real servers: PostGIS 3.4 (`postgres/tests/spatial.rs`),
MySQL 8.4 and MariaDB 11.8 (`mysql/tests/spatial.rs`) and SQL Server 2022
(`sqlserver/tests/spatial.rs`), each with a point and a 241-vertex polygon
(past 1 KiB); the values they returned are decoded by the UI's parser
(`web/src/composables/geo.test.mjs` holds vectors taken from those servers).
Oracle Free 23 with Spatial (`gvenzl/oracle-free:23-full`,
`oracle/tests/spatial.rs`): a point in 4326, a polygon in 8307, a
geometry without SRID, a NULL and a 6,000-vertex line (past 64 KB), read
through the browse query sorted and filtered, through a join with
`ORDER BY` and duplicate column names, through `SELECT *` in a script, and
an object type that isn't a geometry (the hint); the values it returned
are in `geo.test.mjs`. SQLite has a unit test for whole spatial blobs. DuckDB, HANA, TDengine,
ClickHouse, BigQuery, Snowflake, Databricks, Trino, MongoDB, Elasticsearch,
Solr and Neo4j are read from the formats documented for each driver above,
not yet checked against a live server.

## Execution plans

The editor has three actions:

| Action | Shortcut | What it does |
|---|---|---|
| **Estimated plan** | ⌘L | Shows the plan without running anything, writes included. |
| **Run + plan** | ⌘⇧L | Runs the script and shows the results plus the plan with real figures. |

Rules common to all engines:

- Writes are never run twice.
- If the engine can only give real figures by running the statement again
  (`EXPLAIN ANALYZE`), the repeat is done with reads only. Writes show the
  estimated plan.

The diagram follows the SSMS style: the statement on the left, the operators
on the right, and arrows that get thicker the more rows pass through.

**Legend of the "Verified" column:**
- **live:** tested against a real server or an emulator in Docker.
- **fixture:** tested with recorded plans, without a server.
- **emulator without plans:** there is an emulator, but it does not generate real plans.

### Relational

| Engine | Estimated | Real | Verified |
|---|---|---|---|
| SQL Server | `SHOWPLAN_XML` | `STATISTICS XML` (runs once) | live |
| PostgreSQL, TimescaleDB, YugabyteDB, Greenplum, KingbaseES | `EXPLAIN (FORMAT JSON)` | `EXPLAIN ANALYZE`, reads only | live (PostgreSQL) |
| CockroachDB | `EXPLAIN (VERBOSE)` | `EXPLAIN ANALYZE` | live |
| Redshift | text `EXPLAIN` | estimated + results | fixture |
| MySQL 8 | `FORMAT=TREE` | `EXPLAIN ANALYZE` | live |
| MariaDB | `EXPLAIN FORMAT=JSON` | `ANALYZE FORMAT=JSON` | live |
| TiDB | `EXPLAIN FORMAT='brief'` | `EXPLAIN ANALYZE` | live |
| MySQL 5.7, OceanBase, SingleStore, StarRocks, Doris, Databend, GreptimeDB | tabular or text `EXPLAIN` | estimated + results | fixture |
| SQLite | `EXPLAIN QUERY PLAN` (no costs) | estimated + results | live |
| Oracle | `EXPLAIN PLAN` | cursor just executed; needs `SELECT_CATALOG_ROLE` | live |
| Firebird 3+ | `MON$EXPLAINED_PLAN` (only prepares the statement) | estimated + results | live (Firebird 5) |
| SAP HANA | `EXPLAIN PLAN` | estimated + results | fixture |
| Aurora DSQL | `EXPLAIN (FORMAT JSON)` | `EXPLAIN ANALYZE`, reads only | live (via PostgreSQL) |
| Cloud Spanner | `queryMode: PLAN` | `queryMode: PROFILE` | emulator without plans + fixture |
| Denodo, Manticore | **no** | **no** | Neither exposes plans through SQL in a usable format. |
| openGauss, Cloudberry, Greengage, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu | `EXPLAIN (FORMAT JSON)` | `EXPLAIN ANALYZE`, reads only | live (openGauss, Cloudberry, Greengage; the rest via PostgreSQL) |
| RisingWave, Materialize, CrateDB, H2 | text `EXPLAIN` | estimated + results | live |
| Babelfish | PostgreSQL plan as text | real | live |
| Azure SQL, Fabric | same as SQL Server | same as SQL Server | fixture (Fabric's real plan unverified) |
| Neo4j, Memgraph | `EXPLAIN` | `PROFILE` | live |
| Amazon Neptune | `explain=static` | `explain=dynamic` | fixture |
| OrientDB | `EXPLAIN` | `PROFILE` | live |

### Analytical and cloud

| Engine | Estimated | Real | Verified |
|---|---|---|---|
| DuckDB | `EXPLAIN (FORMAT JSON)` | `EXPLAIN ANALYZE` | live |
| LanceDB | DataFusion's `EXPLAIN`; for a vector search, LanceDB's own plan (the KNN, the index it uses and the prefilter) | DataFusion's `EXPLAIN ANALYZE`; `analyze_plan` for a vector search. A write goes through LanceDB's calls and has no plan: the estimated plan skips it and the real one runs it and says there is none | live (local folder) |
| Faiss | none | none | — (a search walks the index as its class says: the lists of an IVF, the graph of an HNSW or every vector of a Flat; `info` says which) |
| ClickHouse, Timeplus | `EXPLAIN json=1, indexes=1` (SELECT only) | estimated + results | live (ClickHouse) |
| Trino, Presto, Starburst | `EXPLAIN (FORMAT JSON)` | `EXPLAIN ANALYZE` | live (Trino) |
| BigQuery | dry run: bytes and tables. There is no operator tree yet, because BigQuery builds the stages only when it runs. | job stages | emulator without plans + fixture |
| Athena | `EXPLAIN (FORMAT JSON)` | `GetQueryRuntimeStatistics` | fixture |
| Snowflake | `EXPLAIN USING JSON` (no costs or estimated rows) | `GET_QUERY_OPERATOR_STATS` | fixture |
| Databricks | `EXPLAIN FORMATTED` | query totals only; there are no per-operator metrics outside the Spark UI | fixture |
| ksqlDB | `EXPLAIN` | estimated + results | live |
| Phoenix | `EXPLAIN` | estimated + results | live |
| Power BI | **no** | **no** | The REST APIs return no plan. DAX plans come only from Analysis Services trace events over XMLA (Premium, Premium Per User and Fabric capacity), which is out of scope, and not at all on Pro. |

### Documents, search, key-value and time series

| Engine | Estimated | Real | Verified |
|---|---|---|---|
| MongoDB | `explain` with `queryPlanner` | `explain` with `executionStats` (without applying writes) | live |
| CouchDB | `_explain` | `execution_stats` | live |
| Cosmos DB | gateway query plan | query and index metrics | emulator (response shape only) + fixture |
| Elasticsearch, OpenSearch | `_validate/query?explain` and `_sql/translate` | `profile: true` | live |
| Solr | `debug=query` with `rows=0`. Solr has no plan without searching, so the search runs but returns no documents. | `debug=timing` | live |
| Cassandra, ScyllaDB | access path based on the keys (partition, index, `ALLOW FILTERING`) | `TRACING` | live |
| DynamoDB | plan **deduced** from the keys: GetItem, Query or Scan. It is not an engine plan, because DynamoDB has none. | consumed capacity | live (DynamoDB Local) |
| InfluxDB 1 | `EXPLAIN` | `EXPLAIN ANALYZE` | live |
| InfluxDB 2 (Flux) | **no**: Flux has no estimated plan | `profiler` package | live |
| InfluxDB 3 | `EXPLAIN` | `EXPLAIN ANALYZE` | live |
| Redis | **no** | **no** | The engine has no execution plans. |
| IoTDB | **no** | **no** | The REST API (v1 and v2) rejects `EXPLAIN`; only the CLI client (Thrift) returns them. |
| Couchbase | `EXPLAIN` (JSON) | `profile: timings` (Enterprise only; in Community, estimated + metrics) | live (Community 8.0) |
| TDengine | `EXPLAIN VERBOSE` | `EXPLAIN ANALYZE`, reads only | live |
| Apache Drill, Dremio | `EXPLAIN PLAN INCLUDING ALL ATTRIBUTES` | query profile | live |
| Arrow Flight SQL | `EXPLAIN (FORMAT JSON)` in DuckDB; text in the others | `EXPLAIN ANALYZE`, reads only | live (GizmoSQL) |
| Apache Calcite Avatica | `EXPLAIN PLAN FOR` | estimated + results | fixture |
| etcd, FerretDB (real) | **no** | **no** | etcd has no plans; FerretDB returns only `queryPlanner`. |

### ODBC presets

The generic preset was tested against SQL Server through Microsoft ODBC
Driver 18, and the Db2 LUW preset against Db2 12.1.5 Community through IBM's
CLI driver for macOS (arm64). The others were written from each vendor's
documentation and need their ODBC driver installed.

IBM's CLI driver for macOS (`clidriver`, whose only library is
`libdb2.dylib`) writes 32-bit lengths, while the driver manager DBine loads
(unixODBC's `libodbc`) uses 64-bit ones. DBine detects such a driver when it connects (it reads
a NULL into a length whose upper half it filled first) and then reads lengths
from their lower half and reads and loads one row at a time. Results come back
correctly, but transfers and loads through it are slower. Without the check,
NULLs read as runs of NUL characters and multi-row loads lost data without an
error. The check runs on the Db2 presets and the SQL Server, Sybase ASE and SQL
Anywhere ones. Another vendor's driver with 32-bit lengths would go undetected.

| Preset | Estimated | Real | Verified |
|---|---|---|---|
| generic (SQL Server) | `SHOWPLAN_ALL` | `STATISTICS PROFILE` | live |
| generic (other servers) | text `EXPLAIN`, if the server accepts it | estimated + results | — |
| Db2 LUW | `EXPLAIN PLAN` + explain tables (if missing, the error says how to create them) | estimated + results | fixture |
| Db2 z/OS | `PLAN_TABLE` / `DSN_STATEMNT_TABLE` (best effort) | estimated + results | fixture |
| Sybase ASE | `SHOWPLAN` + `NOEXEC` | showplan during execution | fixture |
| SQL Anywhere | `EXPLANATION()` | estimated + results | **untested** |
| Hive, Impala, Teradata, Vertica, Netezza, Dameng | the engine's `EXPLAIN` | estimated + results | fixture |
| Ocient | text `EXPLAIN` | estimated + results | **untested** |
| Exasol | **no**: it has no `EXPLAIN` | session profiling | fixture |
| CUBRID (`cubrid`) | **no**: the estimated plan only exists in `csql` | `SET TRACE ON` | fixture |
| Qdrant | **no**: its API has no explain | **no** | The time of each request is in the Monitor and the profiler. |
| Chroma | **no**: its API has no explain | **no** | The monitor shows the heartbeat's round trip. Chroma keeps no log of slow requests. |
| Pinecone | **no**: its API has no explain | **no** | What each search read is in its response (`usage`, `readUnits`). |
| Milvus | **no**: its API has no explain | **no** | The slow queries are in the profiler (they need the management port). |
| Ahnlich, Ahnlich AI | **no**: the protocol has no explain (`GETSTORE` says which indexes a store has) | **no** | Without an algorithm index, each search goes through every entry: Index usage and the Health check say which stores have none. |
| HelixDB | Cypher and SQL (`POST /v2/cypher/explain` and `/v2/sql/explain`); **no** for a native query, which has no plan in the API | the run's time, from the `Server-Timing` header | live on v0.0.19 |
| Weaviate | **no**: its API has no explain | **no** | In a hybrid or BM25 search, the `explainScore` metadata (`"metadata": {"explainScore": true}` in a `SEARCH`, `_additional { explainScore }` in GraphQL) says where each score comes from. The time of each kind of request is in the Monitor, with the metrics port. |
| Informix, GBase 8s | **no** | **no** | `SET EXPLAIN` writes the plan to a file on the server, not over ODBC. |
| Altibase | **no** | **no** | The plan only comes out through its iSQL client. |
| Db2 for i | **no** | **no** | It has no `EXPLAIN` through SQL; plans are seen with Visual Explain. |
| Ingres, Mimer, Caché, Zen, Access, dBase, NetSuite | **no** | **no** | The engine does not return the plan over ODBC. |
| OpenEdge | **no** | `_Sql_Qplan` after running | fixture |
| Ignite 3 | `EXPLAIN PLAN FOR` (syntax unverified) | estimated + results | **untested** |

### Pending verification

They are implemented but still have to be tested against a real server:

- **Cloud without an emulator:** Athena, Snowflake and Databricks. An account
  is needed.
- **Emulators that do not generate real plans:** BigQuery and Spanner.
- **Engines with a heavy Docker image or no image:** Redshift, HANA,
  StarRocks, Doris, OceanBase and SingleStore.
- **ODBC presets:** they need each vendor's ODBC driver.
- **Services without an image:** Aurora, AlloyDB, Cloud SQL, Azure SQL, Fabric,
  Oracle Autonomous, DocumentDB, Keyspaces, Neptune and Azure Databricks (unit
  tests only; those that share an engine were tested against that engine).
- **Flight SQL** against Dremio and InfluxDB 3; **TLS** in Couchbase, TDengine,
  Drill, Dremio, etcd and Flight SQL.

### Refresh statistics from the plan

Where an operator's actual rows were 10 times or more off the estimate, the
plan offers **Update statistics…**
(`Driver::supports_refresh_statistics` and
`Driver::refresh_statistics_script`). It opens the engine's own statement
for the tables behind those operators in a new query tab; DBine never runs
it. Index names, aliases, CTEs, functions and temporary tables are left out,
and each table appears once.

| Engine | Statement |
|---|---|
| PostgreSQL, TimescaleDB, YugabyteDB, Greenplum, KingbaseES, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, openGauss, Cloudberry, Greengage, Yellowbrick, Aurora DSQL | `ANALYZE "schema"."table";` (the schema when the plan names it; otherwise the connection's `search_path` finds the table, as it did for the query) |
| CockroachDB | `ANALYZE "table";` (CockroachDB's alias of `CREATE STATISTICS`) |
| MySQL, MariaDB, TiDB | ``ANALYZE TABLE `db`.`table`;``, with the tables behind the statement's aliases |
| SQL Server, Azure SQL | `UPDATE STATISTICS [schema].[table];` |
| SQL Server over ODBC (`STATISTICS PROFILE` plans) | `UPDATE STATISTICS [db].[schema].[table];` |
| Oracle, Oracle Autonomous Database | one PL/SQL block with `DBMS_STATS.GATHER_TABLE_STATS` for each table, also when the plan names its index |
| DuckDB | `ANALYZE "catalog"."schema"."table";` |
| Trino, Starburst | `ANALYZE "catalog"."schema"."table";` (the connector must support it: Hive, Iceberg, Delta Lake…) |
| Apache Drill | ``ANALYZE TABLE `workspace`.`table` COMPUTE STATISTICS;`` |
| Dremio | `ANALYZE TABLE "source"."table" FOR ALL COLUMNS COMPUTE STATISTICS;` |
| Couchbase | ``UPDATE STATISTICS FOR `bucket`.`scope`.`collection` INDEX ALL;`` |
| Neo4j | `CALL db.prepareForReplanning();` (the whole database) |

### Engines without refreshing statistics from the plan

The option does not appear (`supports_refresh_statistics` is false) where:

- **The plan has estimates only:** without actual rows there is no
  misestimate to fix. Amazon Redshift, RisingWave, Materialize, CrateDB,
  H2 (servidor PostgreSQL), OceanBase (MySQL), SingleStore, StarRocks,
  Apache Doris, VeloDB, Databend, GreptimeDB, SQLite, libSQL / Turso,
  Firebird, SAP HANA, ClickHouse, Timeplus Proton, ksqlDB, Apache Phoenix,
  Apache Calcite Avatica, and the ODBC presets IBM Db2 (LUW),
  IBM Db2 for z/OS, SAP ASE (Sybase), SAP SQL Anywhere, Apache Hive,
  Apache Impala, Teradata, Vertica, IBM Netezza, Dameng (DM), Ocient,
  Cloudera CDP (Hive por HTTP), Spark Thrift Server, Apache Kyuubi, MonetDB,
  InterSystems IRIS, SAP MaxDB, NuoDB, Machbase, Apache Ignite 2,
  Apache Ignite 3, HeavyDB (OmniSciDB), OpenLink Virtuoso and SQream DB.
- **The plan has actual figures but no row estimates** to compare them with:
  Exasol, CUBRID, Progress OpenEdge, Snowflake, Google BigQuery,
  Databricks SQL, Azure Databricks, Amazon Athena, Azure Cosmos DB, OrientDB,
  InfluxDB 1 (InfluxQL), InfluxDB 2 (Flux), InfluxDB 3 (SQL), Memgraph,
  Amazon Neptune, MongoDB, Amazon DocumentDB, FerretDB, CouchDB,
  Elasticsearch, OpenSearch, Open Distro for Elasticsearch, Apache Solr,
  Apache Cassandra, ScyllaDB, Amazon Keyspaces, LanceDB, HelixDB and
  TDengine.
- **The engine has no statement for it:** Amazon DynamoDB (no optimizer
  statistics), Google Cloud Spanner (its optimizer statistics packages are
  built automatically), Microsoft Fabric Data Warehouse (it keeps its
  statistics itself, and its `UPDATE STATISTICS` takes one named
  single-column statistic, not a table), Babelfish for PostgreSQL (it
  refuses `UPDATE STATISTICS`, and the query tab speaks T-SQL, not
  `ANALYZE`).
- **The plan doesn't say which table:** Presto names tables by the
  connector's internal handle; Arrow Flight SQL's statement depends on the
  server behind it; Archivos CSV / Parquet / JSON reads views over files,
  which have no statistics of their own.

## Server monitor

Right click on the connection → **Monitor**. It opens a tab that queries the
server every 2, 5, 10 or 30 seconds (only while visible) with its own
session. It shows:

- cards by group (CPU, memory, connections, activity, network, disk, cache,
  storage, locks, replication);
- cumulative counters as a per-second rate;
- gauges when there is a cap, with a "high" (75 %) and "critical" (90 %) warning;
- tables of sessions, running queries, locks, waits, databases, largest
  objects, replicas and nodes, depending on the engine;
- at the bottom, what the engine cannot report and why.

Each metric says what it measures and how to read it, and where its value comes
from: the view and columns, the function, the command or the API field the
driver reads (the ⓘ next to its name). CPU figures are a share of all the CPUs
the server or process may use, so 100 % means every one of them busy.
**Metrics** chooses which cards show (kept per engine), and clicking a card
enlarges it to the last hour of readings on a timeline with zoom.

All engines have it, except those in the exceptions table. A part that fails
because of permissions is skipped with a note: the rest of the dashboard
still appears.

### What each engine does not report

| Engine | What is missing | Reason |
|---|---|---|
| PostgreSQL and its family, MySQL, MariaDB, Cloud SQL, SingleStore, OceanBase, Doris/VeloDB, Databend, Manticore, Babelfish, Firebird | server CPU | The engine does not expose it through SQL. In managed ones it is in CloudWatch, Cloud Monitoring or the console. |
| Aurora, AlloyDB, Cloud SQL, DocumentDB, Keyspaces, Neptune, Aurora DSQL, DynamoDB | almost all resource metrics | They are only in CloudWatch or Cloud Monitoring. DynamoDB does not query CloudWatch: it adds a dependency and is billed per metric on every read. |
| Azure Cosmos DB, Fabric | CPU, memory, RUs consumed | Only in Azure Monitor or the Fabric Capacity Metrics app. |
| Athena, BigQuery, Databricks, Snowflake | CPU and memory | Services with no visible server: jobs, bytes scanned, slots, warehouses and credits are reported. The Snowflake monitor does not wake a suspended warehouse; the Databricks one does not run SQL, so the warehouse can shut itself down. |
| Cloud Spanner | everything in the emulator | The emulator has no `SPANNER_SYS` or Cloud Monitoring. |
| Cassandra, ScyllaDB | JVM CPU and memory / throughput | Only through JMX (Cassandra) or Prometheus on port 9180 (ScyllaDB). |
| CouchDB, Solr | host CPU (CouchDB), open connections, running queries | The API does not expose them. |
| Redis, MongoDB, InfluxDB | host CPU | They only report the CPU of the process itself. |
| IoTDB, TimechoDB | CPU, memory, disk and network | The DataNode's Prometheus endpoint has to be enabled (`dn_metric_reporter_list=PROMETHEUS`); the form has the "Metrics URL" field. |
| SQLite, DuckDB, libSQL, files | CPU and sessions | There is no server: size, pages, cache and memory are reported. |
| Neo4j Community, Memgraph Community | cache hit rate, QPS, activity | Only in the Enterprise editions. |
| OrientDB | CPU, memory, QPS | Only with the Enterprise profiler. |
| FerretDB | memory, connections, network, `top`, replicas | FerretDB 2 does not implement those `serverStatus` sections. |
| Qdrant | Open connections, cache hits | The API reports neither (the Monitor says so at the bottom). Resident memory and major page faults show whether the data fits in memory. Running optimizations, snapshots and shard transfers are in [Processes](#processes). |
| Chroma | CPU, memory, connections, QPS, cache | It has no `/metrics` and no telemetry: the Monitor shows the heartbeat's round trip, the healthcheck, the pre-flight checks (largest batch, base64), the key's identity, the tenant's databases and the database's collections with their counts and settings, and says so at the bottom. Where the server reports it (Chroma Cloud) it adds how much of each collection is still unindexed (`indexing_status`, untested there); Chroma's own server doesn't, so neither the figure nor its column appear. |
| Pinecone | CPU, memory, latency, request rates | The API reports none of them: they are the project's Prometheus metrics, whose scrape targets DBine lists when the connection has the project's id. The Monitor shows the indexes' state, records and namespaces, how full a pod index is, dedicated read nodes and the Prometheus targets. |
| LanceDB | CPU, memory, sessions and queries | It is embedded: there is no server to measure. The Monitor shows what the tables' manifests say, in total and per table (the first 500 tables, and a note says when there are more): tables, rows, bytes, fragments, small fragments, deleted rows still on disk, indexes and rows no index covers yet. |
| Faiss | Everything | It is a library, not a server: there is nothing running to watch. The facts of each index file (class, vectors, size, lists and graph) are in its properties and in the health check. |
| Milvus | Requests, latency, searches, index builds, compactions, imports and components, without the management port | They live on the management port (9091 by default): `/metrics` and the WebUI's `/api/v1`. The REST API v2 has none of them, and Zilliz Cloud doesn't expose the port. Without it the Monitor shows CPU, memory, disk and the collections' counts, and a note says what is missing. The connection form has the optional field "Puerto de administración (métricas)" (`9091` or a URL). |
| Ahnlich, Ahnlich AI | CPU, request rates, timings, cache hits | `INFOSERVER` gives only the version and the memory its allocator may use and what is left of it; `LISTCLIENTS`, the connected clients; `LISTSTORES`, each store's entries, size and indexes; Ahnlich also reports the cluster's nodes (`ClusterInfo`; the AI proxy has none). Ahnlich keeps everything in memory, so the memory left is what the Monitor watches: when none is left, a write fails. |
| HelixDB | CPU, memory and open connections | HelixDB's API reports none of them. The Monitor shows the counts of nodes, edges and labels (and a table by label), the time the server took to count them, and the elements whose index work is held back; a Helix Cloud gateway gives no status, so there it shows the counts only. |
| Weaviate | CPU, memory, requests and query times, without the metrics port | Weaviate serves its Prometheus metrics on a port of its own (2112 by default), only when the server starts with `PROMETHEUS_MONITORING_ENABLED=true`. The connection's optional **Puerto de métricas** field names it, and the Monitor says at the bottom what a missing port would add. Without it the Monitor shows each node's status, objects, shards, batch and vector indexing queues, and the Raft cluster, from `/v1/nodes` and `/v1/cluster/statistics`. What the connection's key can't read (`read_nodes`, `read_cluster`) leaves a note. |
| **No monitor:** Spark Thrift, Kyuubi, Actian Zen, Mimer, NetSuite, Apache Calcite Avatica, generic ODBC with an unknown engine | everything | The metrics are only in the engine's own UI or API (Spark UI, Zen Monitor, `sqlmonitor`), or the protocol does not expose them. |
| Power BI | CPU, memory, sessions, running queries | The REST APIs don't report them: they are in the Fabric Capacity Metrics app. The Monitor shows DBine's own query rate against the limit, the model's memory (needs model admin on capacity), the size and rows by table, and the last refreshes; the capacity's SKU only when the account may see it. |

### Tested against real servers

PostgreSQL 16, CockroachDB, TimescaleDB, YugabyteDB, openGauss, Cloudberry,
Greengage, CrateDB, RisingWave, Materialize, H2, MySQL 8.4, MariaDB 11.8, TiDB,
Manticore, GreptimeDB, StarRocks, ClickHouse, Timeplus Proton, SQL Server 2022
(native and via ODBC), Babelfish, Oracle 23ai, Firebird 5, libSQL, MongoDB 7,
FerretDB, Redis, Valkey, Dragonfly, Cassandra 5, ScyllaDB, CouchDB,
Elasticsearch, OpenSearch, Open Distro, Solr (standalone and cloud), InfluxDB 1,
2 and 3, IoTDB 1.3 and 2.0, DynamoDB Local, Cosmos DB emulator, Trino, Presto,
Phoenix, ksqlDB, BigQuery emulator, Neo4j (Community and Enterprise),
Memgraph, OrientDB, Couchbase, TDengine, Drill, Dremio, etcd, Qdrant 1.20, Chroma 1.4.4, Pinecone Local, Milvus 2.6 (with and without the management port), Ahnlich, Ahnlich AI, Weaviate 1.41 (with and without the metrics port), HelixDB v0.0.19 and Flight SQL
(GizmoSQL). SQLite, DuckDB and files, with real files.

Unit tests only: Redshift, Yellowbrick, Denodo, KingbaseES, OceanBase,
SingleStore, Doris, VeloDB, Databend, HANA, Snowflake, Athena, Databricks,
Neptune and the ODBC presets without a driver on the machine.

## Completion across databases

In a query tab, completion also reaches the connection's other databases:
their names where a table goes, their tables after `other_db.` (and
`other_db.schema.` on engines with schemas), and their columns after a
table or an alias, as in `SELECT a.…, b.… FROM db_a.t AS a JOIN db_b.u AS b`.
A database's objects are read the first time its name is typed with a dot,
and its tables' columns when the text names them; both stay cached like
the explorer's. It needs nothing from the server beyond the lists the
explorer already reads; the driver declares it with
`Driver::cross_database`, true only where one query can read another
database of the same connection.

It is offered on ClickHouse and Timeplus; MySQL, MariaDB, Amazon Aurora
MySQL, Cloud SQL for MySQL, TiDB, OceanBase, SingleStore, Apache Doris,
StarRocks, Databend, VeloDB and GreptimeDB; SQL Server, Fabric Data
Warehouse, SAP ASE (Sybase) and Netezza; Snowflake, Databricks (and Azure
Databricks), Trino, Presto, Starburst, Dremio, Amazon Athena and BigQuery
(other datasets); DuckDB (attached databases); Amazon Redshift, CockroachDB
and Materialize; Couchbase (`bucket.scope.collection`); Cassandra, ScyllaDB
and Amazon Keyspaces (`keyspace.table`); Oracle, Oracle Autonomous Database
and SAP HANA (other schemas); TDengine; and Virtuoso.

### Engines without it

- **One query reads one database:** PostgreSQL and the engines on its
  protocol that keep that rule (Amazon Aurora PostgreSQL, Cloud SQL para
  PostgreSQL, AlloyDB para PostgreSQL, TimescaleDB, YugabyteDB, Greenplum,
  Greengage DB, Apache Cloudberry, EDB Postgres Advanced Server, Fujitsu
  Enterprise Postgres, KingbaseES, openGauss), Azure SQL Database and
  Babelfish for PostgreSQL (one database per connection), Google Cloud
  Spanner, Azure Cosmos DB, InfluxDB 3 (SQL), OrientDB, Power BI (a DAX
  query reads one semantic model), LanceDB (a query reads the tables of
  its namespace).
- **Not SQL, or no database prefix:** MongoDB, Amazon DocumentDB, FerretDB,
  CouchDB, Qdrant, Ahnlich, Ahnlich AI, Weaviate and HelixDB (one database, `default`),
  Chroma (a request names one collection), Milvus (a request names one
  database), Redis, Valkey, Dragonfly, Neo4j, Memgraph, InfluxDB 2 (Flux),
  Pinecone (a request reads one namespace).
- **Another syntax for the prefix:** IBM Informix and GBase 8s
  (`db:table`), InfluxDB 1 (InfluxQL) (`"db"."retention"."measurement"`),
  Apache IoTDB and TimechoDB (paths under `root`), Apache Drill (workspace
  names hold dots, such as `dfs.tmp`). Each needs its own reading of the
  qualified name: pending.
- **Depends on the server behind it:** Arrow Flight SQL and ODBC (genérico).
- **Not verified yet:** Denodo, RisingWave and Yellowbrick may read
  another database by its prefix; pending a test against a server before
  turning it on.

## Explorer objects by folder

The explorer never reads a whole database. It shows the schemas
(`Session::list_schemas`), then loads each kind folder of a schema when
it's opened, 1,000 objects at a time with **Cargar más**. Completion, the
filter's server search (**Enter**), the pickers and the jumps to a table
search or look up names on the server. All of them go through
`Session::list_objects_page`.

A driver that implements it answers each page with a narrow catalog query:
a `WHERE` on schema, kind and name, and a `LIMIT`. A driver that doesn't
answers `Unsupported`, and the app then pages `list_objects` itself. It
reads the whole list once and serves the next pages from it for a minute,
so a big database's first folder still waits for the whole list.

Each engine below says how its folders are read. Each one was compared
page by page with its whole list, live on the engine's container where
one exists.

**Narrow query (folders, searches and lookups):**

- **SQL Server family:** SQL Server, the legacy-TLS driver and Babelfish
  (live); Azure SQL, Synapse and Fabric (same query, not tested on the
  service).
- **PostgreSQL family:**
  - Live: PostgreSQL, CockroachDB, TimescaleDB, YugabyteDB, Greengage 6
    and 7, openGauss, CrateDB, Materialize, RisingWave and H2.
  - Same query, not tested on the service: Aurora DSQL, Cloudberry,
    Redshift, Denodo, Yellowbrick, KingbaseES, EDB, Fujitsu, AlloyDB,
    Cloud SQL and Aurora PostgreSQL.
- **MySQL family:**
  - Live: MySQL, MariaDB, TiDB, StarRocks, Doris and VeloDB, GreptimeDB,
    and OceanBase.
  - Same query: Aurora MySQL and Cloud SQL for MySQL (live against MySQL),
    SingleStore.
- **Oracle** (and Autonomous Database), **Firebird** 3 and later, **SAP HANA**.
- **Embedded and files:** SQLite, libSQL/Turso, DuckDB (database files and
  folders of CSV, Parquet and JSON).
- **Analytical and cloud:**
  - Databricks: Unity Catalog per schema; `hive_metastore` and foreign
    catalogs through `information_schema`.
  - Snowflake, BigQuery and Spanner.
  - ClickHouse and Timeplus Proton.
  - Trino, Starburst and Presto.
  - Dremio, Apache Drill and Apache Phoenix.
  - Arrow Flight SQL with DuckDB behind it.
  - kdb+.
  - InfluxDB 1, 2 and 3, and TDengine.
- **Documents, search and wide-column:** MongoDB (and FerretDB, DocumentDB),
  Cassandra (and ScyllaDB, Keyspaces), Couchbase, CouchDB, DynamoDB,
  Elasticsearch (and OpenSearch), Cosmos DB.
- **Vector:** Qdrant (live on 1.20.2): each folder reads only `/collections`
  or `/aliases`. Chroma (live on 1.4.4): a database has only collections; a
  folder or a search reads the database's list and cuts it in the tree's
  order (Chroma pages by `limit` and `offset`, not by name, and has no name
  filter), and a lookup by name asks for that collection alone. Pinecone
  (live on Pinecone Local): the databases are the namespaces and the indexes
  are the same in every namespace; `GET /indexes` lists them whole, so a page
  is cut from that list in the tree's order.
  LanceDB (local folder): a namespace's tables are listed and DBine pages
  the list.
  Milvus (live on 2.6.27) lists a database's collections and
  aliases whole, without paging, so each folder reads only the list it needs
  and is cut from it; partitions are listed per collection, only for their own
  folder and only the ones a user made (`_default` and a partition key's
  `_default_<n>` are Milvus's).
  Ahnlich and Ahnlich AI (live): each folder is a schema
  (`public` and the ones the connection names) and reads only its own
  `ListStores`, which the server gives whole, with no paging or name filter;
  the page is cut from that list in the tree's order.
  HelixDB (live on v0.0.19) has no list of labels in its API: a read that
  groups by `$label` gives them whole and a page is cut from that list in the
  tree's order; there is no folder for vectors or indexes, because listing them
  would mean probing every label.
  Weaviate (live on 1.41) lists its collections, each
  collection's tenants and its aliases whole, without paging or a name
  filter: a page reads only what its folder needs (the collections' folder
  never reads a tenant) and is cut from it in the tree's order.
- **Graph:** Neo4j, Memgraph, OrientDB.

BigQuery answers each folder, search and lookup with an `INFORMATION_SCHEMA`
query job: it bills the minimum of a query (10 MB) and shows in the
project's job history. Without permission to run jobs it reads the whole
list, as before.

**In part (the rest reads the whole list once):**

| Engine | Read narrowly | Read whole, and why |
|---|---|---|
| ODBC (every preset) | A schema's tables and views, through `SQLTables` for that schema | Routines, sequences, synonyms and types, searches across schemas and objects without a schema: ODBC's catalog calls can't match names ignoring case or page. |
| Elasticsearch, OpenSearch | Folders | Searches and lookups that can find indices: a wildcard leaves out hidden indices behind an alias and data streams' backing indices, which the list shows. |
| DynamoDB | Tables, and one table's indexes | Searches and lookups across every table's indexes: each table takes a `DescribeTable` call. |
| IoTDB, TimechoDB | Searches and lookups (`SHOW DEVICES … WHERE DEVICE CONTAINS`) | Folders: devices come in the schema tree's order and can't be paged by name. |

**Whole list once (no narrow query):**

| Engine | Reason |
|---|---|
| Power BI | Its objects come from one read of the whole model, which hierarchies, relationships and the auto date/time exclusion need. |
| Amazon Athena | `ListTableMetadata` can't filter by kind or keep an order, and returns 50 at a time. An `information_schema` query per folder would be queued and billed, and AWS documents it as unreliable on big Glue catalogs. |
| Arrow Flight SQL on other engines (DataFusion, InfluxDB 3, Dremio over Flight…) | The protocol's `GetTables` can't page or filter by kind. Dremio has its own driver, which reads narrowly. |
| Avatica (generic) | Its metadata calls list everything, and the database behind it is unknown. |
| Solr | Its collection and core listings have no name filter or paging. |
| Neptune | Its only catalog is the statistics summary, one document for the whole graph. |
| ksqlDB | `SHOW STREAMS`, `TABLES` and `TOPICS` take no filter, order or limit. |
| Manticore | It lists its tables only with `SHOW TABLES`. |
| Databend | Its sequences come only from `SHOW SEQUENCES`. |

Not applicable: Redis, Valkey, Dragonfly and etcd. Their keys are searched
page by page already (key search), and their tree never lists objects.

## Engines that are not there yet

Known engines that DBine does not support, and why.

| Engine | Status | Reason |
|---|---|---|
| Google Firestore, Google Bigtable, Amazon Timestream, Salesforce, Salesforce Data Cloud | pending | Each one needs its own driver (REST or gRPC) and cloud authentication; it is still to be decided whether they get built. |
| Apache Kylin | pending | The REST API is simple, but the test image asks for about 10 GB of RAM. |
| Huawei GaussDB (managed) | no | It only offers SHA-256 or SM3 authentication, which the PostgreSQL client does not implement. openGauss is supported, with MD5 passwords. |
| Teiid | no | Discontinued project with no image to test it. |
| HSQLDB, Apache Derby, embedded H2 | no | They only have a Java client. H2 is supported through its PostgreSQL server mode (`-pg`). |
| DolphinDB | no | It has no ODBC driver of its own. |
| Raima RDM | by DSN | Its ODBC driver does not document a DSN-less connection: use the generic preset with a DSN. |
| Windows Management Instrumentation | no | It only exists on Windows and is not a database. |
| Jennifer, SnappyData, GemFire XD | no | Jennifer is an APM; SnappyData and GemFire XD are discontinued and only have JDBC. |
| SQL Server Analysis Services and Azure Analysis Services | no | The REST APIs of the Power BI service don't serve them: they are reached only through XMLA (the Analysis Services protocol), which DBine doesn't speak. The `powerbi` driver's dialect (`powerbi`) leaves room for a driver with the same language, DAX, over XMLA. |

## KDB+ (kdb+ and q)

The `kdb` driver (`crates/drivers/kdb`) speaks kdb+'s IPC protocol itself:
the handshake, sync queries, every q type (temporal ones from 2000-01-01,
nulls and infinities), tables and keyed tables, dictionaries, lambdas,
errors and compressed messages. TLS is q's `tcps`, with `SSL_VERIFY_SERVER`
and `SSL_CA_CERT_FILE`.

**What it does:**

- **Explorer:** tables, views, functions and other variables of the root
  namespace and of the user's namespaces (`.ns.t`, one-letter ones like
  kdb+tick's `.u` included); kdb+'s own namespaces (`.q`, `.Q`, `.h`, `.j`,
  `.o`, `.z`) are left out. One protected round trip lists them all: a
  namespace that can't be read leaves out only itself. Partitioned tables
  (an HDB's, `.Q.qp`) and splayed tables show in folders of their own.
  Columns and types come from `meta`, the key from `keys`.
- **Query editor:** q, one statement per line as kdb+ loads a script (a
  line that starts with a blank continues the one above; `/` comments and
  blocks; `\` system commands). Each statement is its own result.
- **q in the editor:** the editor knows q by the driver's dialect (`q`)
  and so does a `.q` file before it has a connection. Highlighting covers
  comments (`/` at the start of a line or after a blank, `/` … `\`
  blocks, a lone `\` that ends the script), strings with escapes, symbols
  (`` `sym ``, `` `a`b ``) and file handles (`` `:path ``), numbers with
  their type suffixes, temporal literals, nulls and infinities (`1j`,
  `2.5e`, `0x2a`, `2026.11.03`, `12:00:00.000`, `0N`, `0w`, `0Nd`), q-sql's
  keywords, the built-ins and the `.Q`, `.z`, `.h` and `.j` namespaces,
  adverbs and iterators, operators, and system commands (`\l`, `\t`,
  `\d`) at a line's start. Completion offers q's keywords and built-ins,
  the connection's tables, views, functions and variables (namespaced ones
  like `.u.upd` included) and the columns of the tables the statement at
  the cursor names, loaded when first needed; after a backtick it offers
  only names, as symbols. ⌘/ comments lines with `/`; the built-in
  snippets are q (`sel`, `selw`, `agg`, `meta`, `cnt`, `aj`, `upd`, `ins`,
  `ups`, `del`). The `:name` query parameters are off in q (`:x` returns
  and `x:y` assigns), and there is no formatter for q.
- **Data:** a table opens with `select[N] from t`, a partitioned one by
  index (`.Q.ind`), which reads only the partitions those rows are in; the
  grid's filters and sort are q (each value cast to the column's type on
  the server), with a filter on the partition column (`date`, `month`,
  `year`, `int`) first in the `where`. Edited, added and deleted rows
  become `update`, `insert` and `delete` on the table by name. Views,
  variables, and partitioned and splayed tables (whose columns are files on
  disk) are read only in the grid.
- **Big results:** for the grid, the server measures a result (`-22!`)
  before sending it: one over 4 MB with more rows than the grid shows comes
  back as its first rows and its count, marked partial. Export, charts and
  tasks get the whole result.
- **Read-only connections and server-enforced reads (MCP, AI assistant):**
  each statement runs inside `reval` (kdb+ 3.6+), which refuses writes on
  the server, after a client-side check that refuses anything not plainly a
  read. On a server without `reval` (before kdb+ 3.6) nothing on the server
  can stop a q statement from writing, so a read-only connection runs only
  the queries DBine writes to open a table, view or variable and the system
  commands that show something; other statements need a writable
  connection or kdb+ 3.6+. The same limit applies to MCP and the
  assistant's reads there, approved or not (they run on the read-only
  session).
- **Monitor:** memory (`.Q.w[]`), open connections (`.z.W`), version, host,
  threads and port; a connection can be closed (`hclose`).
- **Cancel:** it closes the connection and the next query opens a new one.
  kdb+ has no request to stop a query from a client: the server finishes it
  on its own.
- **Table designer and definition:** `t:([k:`long$()] c:`symbol$())`.
- **Foreign keys (ER diagram, jump by key, dependencies):** a linked
  column (an enumeration over a keyed table, `` `t2$ ``, `meta`'s `f`) is a
  foreign key to that table's key. The whole catalog (columns, keys and
  links of every table) comes in one protected round trip. A link to a
  table keyed by several columns is left out: its cells are the row's
  index, nothing the other table's columns pair with.
- **Bulk load (migrations, imports, notebook writes):** rows go to kdb+ as
  IPC messages of one typed columnar table each (up to 50,000 rows), the
  function and its arguments as q objects, never as q text built from the
  values. Each column is built as a vector of the target column's type
  from `meta` (nulls as q's typed nulls); a column whose values don't
  convert (`0W`, a timespan in q's form…) goes as strings, cast on the
  server as the insert scripts do. A keyed table takes the rows by
  `upsert` (a key already there is updated), any other by `insert`; a
  load may give only some columns (the rest get nulls). Partitioned and
  splayed tables are refused, as in the grid. kdb+ has no transactions:
  each message's rows are in the table once it's answered.
- **Chart aggregation on the server:** the chart's query (one q statement
  that gives a table, keyed or not) goes inside
  `select … by … from 0!(query)`, sorted by the groups (`xasc`) and cut
  past the chart's group limit, so the whole result is aggregated on the
  server. The measures follow SQL's: `count` of a column counts its
  non-null cells, and sum, average, minimum and maximum skip nulls and give
  none over a group without numbers. Columns q-sql can't name, several
  statements and system commands aggregate in DBine instead.
- **Compare schemas, sync and Modify…:** tables in memory change with q,
  one statement per change, each rebuilding the table and assigning it
  back: a new column with its type's null (`t:update c:first `long$() from
  t`, `count[i]#enlist ""` for strings), a dropped one with `delete`, a new
  type with a cast (`` `float$c ``, `string c`, `"J"$c`, `` `$c ``; where q
  has no cast, such as `guid` to `long` or a general list, the script says
  so and leaves the column alone), the key with `0!` before and `xkey`
  after. New tables are the designer's DDL, dropped ones
  `![`.;();0b;enlist `t]`. Every script checks on the server first that
  the table isn't on disk (`.Q.qp`) and that a table it creates doesn't
  exist yet (a q assignment would replace it), and warns that the changes
  live in the process's memory until saved.
- **Rename:** tables in memory and their columns (`xcol`), root views
  (defined again from their definition on the server), functions and
  variables within their namespace (a function resolves its globals in the
  namespace it was defined in), and top-level namespaces (the dictionary
  copied, then the old one deleted). Each rename is one statement that
  checks on the server first that the old object is still there, that the
  new name is free and that nothing is on disk. q code that names the
  renamed object is listed, not rewritten.
- **Schema conversion:** to and from the other engines (`dbine-schema`'s q
  dialect): the key is the primary key, q types map to the neutral ones
  and back ([`schema-conversion.md`](schema-conversion.md)).
- **Attributes as indexes:** `s#`, `u#`, `p#`, `g#` are read from `meta` as
  one-column indexes (`u#` unique), so they show in the structure, the
  designer, compare, sync, the ER diagram and the script generator. The
  designer and sync set them with `` update c:`g#c from `t `` and take them
  off with `` `# `` (on-disk tables refused), after column casts (a cast
  drops the attribute), with a warning when `u#`, `s#` or `p#` would fail on
  the data. Conversion maps a unique one-column index to `u#` and any other
  to `g#`; attributes become indexes in other engines.
- **Sync by rows (Compare data):** between kdb+ processes. Each side counts
  and hashes its buckets on the server: the `md5` of each row's
  serialization (`-8!`) over canonical values (integers as longs, symbols
  and enumerations as strings), so `int` and `long`, symbol and string
  compare equal. The buckets are ranges of an integer key, or a hash of the
  key otherwise, and the 64-bit hash sums are exact. Only the changed
  buckets' rows are read (typed, in pages of 50,000 rows by index, filtered
  on the server). The target stages them in `.dbine_stage` and one request
  deletes, updates and inserts, building the new table and assigning it in
  one step: kdb+ has no transactions, but a failed sync leaves the table as
  it was. On a read-only connection the summaries and reads run inside
  `reval`.
- **Clone:** kdb+ to kdb+: tables in memory with their key and types
  (created only when the name is free, so a resumed clone runs again),
  their data, attributes and linked columns, every function (defined from
  its source in its own namespace) and the root's views. The target checks
  that each text is one lambda or one view before defining it.
- **Notebook write cells:** every mode. Insert is one `insert` (on a keyed
  table a key already there or repeated is refused); update and
  insert-or-update work by the chosen key on any table in memory; replace
  keeps the table's columns, types and key. The rows are staged as typed
  IPC tables and applied in one step, so a failure leaves the table as it
  was. A migration that empties a kdb+ table (copy again, resume) does it
  in place with `` delete from `t ``.
- **Row counts (documentation, migrations):** tables in memory and splayed
  ones by `count`, which reads nothing; partitioned ones only from what
  kdb+ already counted (`.Q.pn`), otherwise left out. One protected round
  trip, inside `reval` on read-only connections.
- **Health check:** from the process itself: memory against the `-w` limit
  (or the machine's without one), memory kept but unused under `\g 0` (fix:
  `.Q.gc[]`), interned symbols (never freed), handles with more than 64 MB
  queued (slow subscribers), no query timeout (`\T 0`, fix: `\T 60`), a port
  with no `-u`/`-U`/`.z.pw`, the TLS mode (`-E`) and servers without `reval`.
  Offered on the connection, which is kdb+'s database.
- **Properties:** garbage collection (`\g`), query timeout (`\T`), display
  precision (`\P`), UTC offset (`\o`), date format (`\z`) and, when started
  with `-w`, the memory limit (`\w`, which kdb+ only raises), applied as
  system commands on the user's click and refused on read-only connections;
  version, port, threads, command line and memory as facts. Changes last
  until the process restarts. `\p` (it would close DBine's own port) and
  `\s` (command line only) aren't offered.
- **Namespaces as schemas:** each namespace (`.ns`, kdb+tick's `.u`) is a
  schema: the explorer groups its tables, views, functions and variables
  under it once there are two (`.ns.t` is `t` of `.ns`), and the root's
  objects stay at the connection. **New schema…** creates an empty
  namespace (`` `.ns set (enlist`)!enlist(::) ``, refused on the server if
  the name is taken) and **Drop schema…** removes it
  (`` ![`;();0b;enlist `ns] ``), with its objects or, without them, only when
  the server finds it empty; empty namespaces are listed. kdb+'s own
  (`.q`, `.Q`, `.h`, `.j`, `.o`, `.z`) and DBine's `.dbine_stage` are never
  created, dropped or written. Every action on a namespace's object uses its
  q name, and saved references that name it whole (`.ns.t`) keep working.
  Migrations into kdb+ keep each source schema as a namespace (`sales` →
  `.sales`, the default schema to the root) with no `CREATE SCHEMA`: a
  namespace comes with its first table. A new function from a namespace
  goes into it; a new view goes to the root, the only namespace where
  kdb+ defines views over IPC.

**Not available, and why:**

| Feature | Reason |
|---|---|
| Execution plans | kdb+ has none. |
| Profiler | kdb+ keeps no record of the queries it receives, which is what DBine's Profiler shows; capturing them would mean replacing the running process's message handlers (`.z.pg`, `.z.ps`). kdb+ 4.0's `.Q.prf0` samples another process's call stack, a different tool. |
| Manual transactions (Commit / Rollback) | kdb+ has no transactions; DBine's own multi-row changes (sync, write cells) are applied in one step instead. |
| Comments on objects | q objects have no comments. |
| Cancel another client's query, Locks | kdb+ runs one request at a time and has no request to stop another one's. |
| Create or drop databases, Backups | A kdb+ process is one namespace tree; an on-disk database is files the server reads, saved with q (`.Q.dpft`, `set`), not through a backup command. |
| Users and permissions | kdb+'s users are a file given at start-up (`-u`, `-U`) or the process's own `.z.pw`: there's nothing to list or grant over IPC. |
| Sync, Modify… and Rename of partitioned and splayed tables | Refused, with the reason: each column is a file on disk, and changing it means rewriting the database with q on the server (dbmaint, `.Q.dpft`), which DBine doesn't do. Compare doesn't load them yet (`database_schema` lists tables in memory). |
| Sync of views and functions | Compared, but not dropped (no statement to do it from DBine) and created from their bare definition (the lambda or the view's expression, without `name:` / `name::`): pending. |
| Enumerations, general lists, indexes of several columns in conversion | Enumerated columns read as `symbol`; a general list has no neutral type and is reported for review; an attribute is one column's, so a multi-column index is left out and reported. |
| Index usage | kdb+ keeps no statistics of how often an attribute is used. |
| Sync by rows and write cells on partitioned and splayed tables | Refused, as in the grid: their columns are files on disk. |
| Renaming a view outside the root namespace | Over IPC kdb+ defines a view only in the root. |
| Moving a function or variable to another namespace by renaming it | A function stays bound to the namespace it was defined in. |
| Renaming a namespace that holds functions, views, tables on disk or tables other columns link to | kdb+ binds functions and links to a namespace by name, so they would stop working once it's gone. |
| Clone of tables on disk, views outside the root namespace, projections and compositions, other variables | DBine doesn't write a database's files; over IPC kdb+ defines a view only in the root namespace; a projection has no source text of its own; variables aren't tables, views or functions. Each one left out is named in the clone's notes. |

**Tests:** the IPC codec, the script splitter, the read-only check and the
q the grid writes have unit tests; `tests/fake_server.rs` runs the driver
against an in-process server that speaks the protocol (connect, a refused
login, the explorer, scripts and errors, read-only, cancel and reconnect).
`tests/live.rs` runs against a real kdb+ (KDB-X) in a `dbine-test-kdb`
container built from `tests/docker/Dockerfile` with a KX license: tables,
types and edits, partitioned and splayed tables, namespaces, big results,
read-only through `reval`, cancel and dropped connections, server requests,
every q type, TLS (`tcps`, verified and pinned), foreign keys (a linked
column, and one over a compound key left out), a bulk load of 100,000 rows
of ten types (count, types kept, values, a keyed table by `upsert`) and
charts aggregated on the server (groups, a split, the group limit, a total
over a keyed result) through `reval`.
The sync, rename and
conversion scripts have unit tests (`src/sync.rs`, `dbine-schema`'s
`dialect/kdb.rs` and `tests/kdb.rs`); `dbine-schema`'s `tests/kdb.rs` also
runs them against the same kdb+: a PostgreSQL table converted and created
with the sync's create (checked with `meta` and a row), a kdb+ keyed table
read and converted to PostgreSQL and through SQLite back to q, a sync that
drops, adds and casts columns and changes the key (checked with `meta` and
the values), column and table renames, a drop, and a splayed table refused
both by DBine and by the server-side check. `tests/live_data.rs` runs a sync
that finds and fixes differences (keyed and unkeyed tables, range and hash
buckets, every depth, a read-only source, the same hashes on two kdb+
processes), every write mode and a clone between two kdb+ processes (the
`dbine-test-kdb-tls` container is the second); `tests/live_meta.rs` the row
counts, the health checks and every property, on read-write and read-only
sessions, and attributes set, removed and kept through a sync.

## Power BI (semantic models)

The `powerbi` driver (`crates/drivers/powerbi`) talks to the semantic models
of the Power BI service and Microsoft Fabric through Microsoft's public REST
APIs only (no XMLA, no local Analysis Services). One connection is a
cloud, an account and optionally a workspace; each semantic model is a
"database". It signs in with Microsoft Entra ID
([`cloud-authentication.md`](cloud-authentication.md#power-bi-and-fabric-semantic-models-entra-id)).

**What it does:**

- **Explorer:** per model, tables, calculation groups, measures (under
  their home table), hierarchies, relationships, DAX user-defined functions,
  security roles (RLS), perspectives and shared expressions; the structure
  with relationships as foreign keys, and each object's definition (a
  measure as `MEASURE 'T'[M] = …` with its type and format string, a
  calculated table as `TABLE 'T' = …`).
  Where the metadata comes from depends on the account (three tiers, below).
  Names are quoted as DAX quotes them (`'Sales'`, `'Sales'[Amount]`).
- **Query editor:** DAX, one unit per `DEFINE` plus its `EVALUATE`s (or per
  bare `EVALUATE`), with highlighting, completion of tables, columns,
  measures and functions, hover on tables, columns and measures, snippets
  and `.dax` files
  ([`query-editor.md`](query-editor.md#dax-power-bi)). A unit must start with
  `DEFINE` or `EVALUATE`: anything else is refused before any request, and
  DAX queries can't change a model.
- **Query API:** `executeDaxQueries` (Arrow, several `EVALUATE`s in one
  request) where the model takes it, else `executeQueries` (JSON, one
  `EVALUATE` per request). The automatic choice tries Arrow first, on Pro
  workspaces too, and falls back to JSON for that account and model when the
  service answers 404, 405 or 501, the tenant setting for XMLA endpoints
  error, or a shared-capacity refusal (for the driver host's life), or any
  other "not available" refusal (for 10 minutes, then Arrow is asked again).
  A paused or inactive capacity fails that query only. The fallback is said
  once, and DBine's own metadata reads never change the choice. The rate
  window is 120 calls per minute per user (40 for Arrow on Pro, Premium Per
  User or an unknown SKU), shared by every session; DBine's background reads
  leave the last 20 %, and a wait over a second says so.
- **Data:** a table opens with `EVALUATE TOPN(n, 'T')`, a measure with
  `EVALUATE { [M] }` (its grand total), a hierarchy with `SUMMARIZECOLUMNS`
  over its levels. Per-column filters and sorting go to the server in DAX
  (see their sections).
- **Structure for compare, migration and DataFrame SQL:** tables read whole
  (`read_batches`): Arrow in one stream, after counting the rows with
  `COUNTROWS`, and with a row limit above that count (a read that returns
  fewer rows than counted, or reaches the limit, is an error). On
  `executeQueries`, by pages that ask only for the wanted columns and the
  key, ordered by a unique column (the blank key is read first); a table
  with no unique column is paged with `TOPNSKIP` ordered by every column, up
  to 2,000,000 rows, and past that the read fails with the reason. Both
  paths count the rows again at the end and fail if the table changed during
  the read. A read is never returned partial.
- **Charts over the whole result:** `GROUPBY` on the server for a one-`EVALUATE`
  query (see [Chart aggregation](#chart-aggregation-over-the-whole-result)).
- **MCP and the AI assistant:** a query that is one unit with one
  `EVALUATE` runs without asking (the service itself only runs DAX queries,
  which can't write); anything else asks, as on other engines
  ([Server-enforced reads](#server-enforced-reads-mcp-and-the-ai-assistant)).
  The assistant gets the model's structure with its measures
  (`measure 'T'[M]`) and a DAX hint (DAX is not SQL; how tables, columns
  and measures are written, `DEFINE`, `TOPN`, `BLANK`). The driver's own
  admin commands are refused to MCP reads.
- **Refreshes:** the models' refresh history, refresh now, cancel and
  schedules, as server jobs and in the scheduler designer
  ([`server-jobs.md`](server-jobs.md#power-bi-refreshes)).
- **Administering a model (owner decision D4):** grant, change and revoke a
  user's or group's rights on the model (Read, Build, Reshare), rename the
  model, edit its description and delete it. Each is a script shown before
  it runs, and every one is refused on a read-only connection before any
  request. Workspace administration is out of scope. See
  [`users-and-permissions.md`](users-and-permissions.md#power-bi-model-permissions)
  and [`rename.md`](rename.md#renaming-a-database).
- **Also:** dependencies, search, health check, database properties (facts,
  plus the model's description), approximate rows (the table's row count),
  object comments, the Monitor (DBine's own call rate, model memory, sizes
  by table and the last refreshes), the ER diagram and the database
  document, compare schemas (compare only), schema conversion from a model's
  types, and bulk transfer and data compare as a source. Models can be
  compared with their source database with the
  [query compare](#data-compare).
- **Metadata tiers.** `INFO` functions on capacity (Premium, Premium Per
  User, Fabric, Embedded) give a model admin everything, and a Read/Build
  user tables, columns, measures and relationships (`INFO.VIEW.*`). The
  Fabric definition API (`getDefinition`, TMSL) serves a user with write
  permission, on Pro too, and is on by default (**Leer la definición
  completa del modelo**; it asks for `SemanticModel.ReadWrite.All` and only
  reads). `COLUMNSTATISTICS()` serves anyone with Build on Pro: tables and
  columns only. Column types there are inferred from each column's minimum
  and maximum, and numeric columns are reported as Double because whole and
  decimal columns can't be told apart, so transfers and schema conversion
  make floating-point columns for them. The minimum and maximum are never
  stored. "Enter data" rows embedded in an M source are replaced by a
  placeholder, and values that look like secrets (URL query parameters,
  record fields or `let` names such as Authorization, api_key, token,
  password or names ending in Key) are masked. Without write permission the
  expressions are hidden and listed as unreadable. Auto date/time tables and
  their relationships are hidden in the explorer, the ER diagram, schema
  compare, dependencies and the relationship checks; a health check reports
  them.
- **Connecting:** opening a model by name uses the last listing of the
  account's models (up to six hours old) and refreshes it in the background,
  so a connect doesn't scan every workspace; when a scan is needed and the
  tenant has many workspaces, set the workspace on the connection. A model
  id still opens when the scan doesn't finish in time, through the endpoints
  without a workspace. A repeated name in one workspace gets ` [<8 hex of
  its id>]`.

**Tested.** There is no Docker image or emulator for Power BI and no tenant
was available while it was built, so **nothing was tried against the real
service**. What exists: unit tests with fixtures shaped like Microsoft
Learn's samples and fake servers (the HTTP layer, the sign-in flows, both
query APIs' parsing including Arrow with LZ4, the splitter, the generated
DAX, metadata in each tier, refreshes, the admin commands, and that a
read-only connection sends no write whatever the token's scopes), and tests
of the app side with the fake driver and the real splitter. Live tests are
written (`crates/drivers/powerbi/tests/live*.rs`, all `#[ignore]`, read
`DBINE_TEST_POWERBI_*`) and have not been run. Everything below follows
Microsoft Learn. Still to check against a tenant: whether `executeDaxQueries`
works on Pro and the text of its refusals; the real `executeQueries` error
bodies and positions; Arrow past `resultSetRowCountLimit` and the 1,000,000
default; whether `INFO.VIEW.*` runs for Read/Build users and whether one
refused `EVALUATE` fails a multi-`EVALUATE` request; `GROUPBY` over extension
columns; the column names Arrow returns; `TOPNSKIP` ties; the cost of
`COLUMNSTATISTICS` on DirectQuery models; `getDefinition` on Pro; whether a
grant adds to or replaces an existing right; the owner-only schedule `PATCH`,
enhanced refresh and cancel; the Fabric `PATCH` of a model; consent for
DBine's app and the Azure CLI client's sign-in; and the sovereign clouds.

**Not available, and why:**

| Engine | What is missing | Reason |
|---|---|---|
| Power BI | Execution plans, Profiler | The REST APIs have no plan or trace call. DAX query plans and traces come only from Analysis Services trace events over the XMLA endpoint, which exists on Premium, Premium Per User and Fabric capacity and needs Microsoft's own protocol stack (MSOLAP), with no Rust client. XMLA is out of scope for this version (decision of 2026-11-13). On Pro workspaces it doesn't exist at all. Other clients' queries are also stored by Fabric workspace monitoring and Log Analytics in Kusto, and DBine has no Kusto driver. |
| Power BI | Processes, Locks, ending sessions, cancelling another client's query | The REST APIs list no sessions, locks or running queries and have no cancel call; they are XMLA's `DISCOVER_SESSIONS`, `DISCOVER_LOCKS` and `<Cancel>` (out of scope, as above). |
| Power BI | Cancelling a running query on the service | Neither `executeQueries` nor `executeDaxQueries` can be cancelled: the tab stops waiting at once and the service finishes the query (`executeDaxQueries` runs with the connection's **Tiempo máximo de consulta**; `executeQueries` has no server timeout, so DBine waits that long). |
| Power BI | Measures, relationships, hierarchies, roles and definitions for a Build-only user on a Pro workspace | `executeQueries` doesn't run `INFO` functions, and the definition API needs write permission on the model; with only `COLUMNSTATISTICS()` the explorer shows tables and columns. |
| Power BI | Editing the model's definition (the designer, Modify…, sync scripts, rename of objects inside the model, clone, test data, notebook write cells, import into a table, the generated structure script) | Decision of 2026-11-13: DBine reads a model's definition and administers the model (rights, name, description, delete) but never writes its definition, which would be `updateDefinition` of Fabric or TMSL over XMLA. |
| Power BI | Editing data (cell edits, adding and deleting rows, bulk load, native copy, write modes, row sync) | An imported model has no row API: only deprecated push datasets take rows through REST, and DBine doesn't support them. |
| Power BI | Creating a model, and creating users, roles or passwords | A model is published from Power BI Desktop or created in Fabric from a definition, which DBine doesn't write. Users and groups are Microsoft Entra ID identities, and RLS roles are part of the model's definition. |
| Power BI | Granting or revoking **Write**, granting to service principals, removing a right the user holds through a workspace role | The model-user API neither adds nor removes Write and takes no service principals; a workspace role gives its rights to the model, and they change by changing the role in the workspace. Refused with the reason before any request. |
| Power BI | Workspace administration (workspace roles, creating workspaces) | Outside what DBine does with a model (decision of 2026-11-13). |
| Power BI | Backups, and the DBine copy | The REST APIs have no backup call: model backup and restore are XMLA commands on capacity with an ADLS Gen2 account attached. A DBine copy is a script of DDL and inserts, which a model doesn't take. |
| Power BI | Index usage and disabling indexes | VertiPaq keeps dictionaries and segments, not indexes. |
| Power BI | Manual transactions, `USE` | DAX queries have no transactions, and a query reads one model. |
| Power BI | Completion across databases, queries across models | A DAX query reads one model (see [Completion across databases](#completion-across-databases)). |
| Power BI | Query parameters (`:name`) | The query APIs take the DAX text and nothing else, and DAX has no marker for a parameter. A notebook's `{{name}}` parameters work, written as DAX literals. |
| Power BI | Format code | No reliable DAX formatter runs in the browser, and the hosted ones would receive the user's code. |
| Power BI | Result columns of an empty `executeQueries` result | The JSON API returns rows as objects, so with no rows there are no column names (`executeDaxQueries` returns the schema). DBine's own table browses take the columns from the metadata. |
| Power BI | Results past 100,000 rows, 1,000,000 values or 15 MB on `executeQueries` | The API's cap. The grid marks the result partial with a warning; exports, charts, notebook loads and the query compare fail rather than write or compare a partial result. Tables are read whole (see above); arbitrary queries aren't. A result cut by DBine's own cap (a chart's 1,000,000 rows, a notebook's row limit) is capped as on every engine. |
| Power BI | Monitor: CPU, sessions, running queries | The REST APIs don't report them (the Fabric Capacity Metrics app has them). Model memory needs model admin on capacity. See [Server monitor](#what-each-engine-does-not-report). |
| Power BI | A DAX query builder | **Explicit pending item** (decision D7): the builder writes `SELECT` with joins; DAX needs its own (columns, measures and filters into `SUMMARIZECOLUMNS` and `TREATAS`). |
| Power BI | Code quality: unqualified columns and qualified measures the script doesn't define | The DAX rules and rewrites are in (see [Code quality](#code-quality) and [Optimize query](#optimize-query)), but the analysis is text only: `qualified-measure` knows the measures the script defines, each with its table (it flags `'T'[M]` only when `M` is a measure of `'T'`, so another table's column with the same name isn't flagged), and `unqualified-column` the columns it writes with their table where only a column fits. A model measure written with its table, or a column the script only writes without one, needs the model's names in the editor, the way `unknown-table` and `unknown-column` check SQL; without them, the `dax_filter_to_keepfilters` rewrite (marked to compare first) can't tell a model measure written with its table from a column, and the rewritten query fails with an error instead of giving another result. **Explicit pending item.** |
| Power BI | A measure's type on hover when the metadata comes from the model's definition | TMSL leaves out a measure's type (the engine works it out from the expression); with the `INFO` functions the hover shows it. Without write permission the `INFO` functions hide the expression, so the hover shows the measure's description, type and format string only. |
| Power BI | GCC High, DoD and China | They work with **Propia (Client ID)** (an app registered in that cloud) and were not tried. The Fabric definition API, and so renaming and describing a model, is offered in the public cloud only. |
| Power BI | Models of **Mi área de trabajo**: renaming, describing | Fabric's update call names the workspace, and **Mi área de trabajo** has no workspace id. |
| Power BI | The phone companion's server jobs | The phone app has no server jobs: its list of requests is closed ([`mobile-security.md`](mobile-security.md)), so refreshes don't reach it. |

## Per-column filters on table data

The filter row under the headers (`Driver::filtered_browse`) is applied on
the server: the driver adds the filters to its own browse query. When an
engine cannot apply a filter, the UI filters the rows already loaded (up to
the chosen row limit) and says so in the filter bar, with the reason.

| Engine | How it filters | What is filtered over the loaded rows |
|---|---|---|
| PostgreSQL and variants, DSQL, SQLite, libSQL, DuckDB, SQL Server, Oracle, SAP HANA, Firebird, Athena, Trino, Flight SQL, Dremio | standard `WHERE` (`ILIKE` in PostgreSQL) | — |
| MySQL and variants, ClickHouse, TDengine, Drill, BigQuery, Spanner, Databricks, Snowflake, Phoenix, InfluxDB 3, IoTDB | `WHERE` with the dialect's quotes and literals | IoTDB: on `Time` only comparisons |
| Manticore | `WHERE` with `REGEX()` for text | "does not contain" |
| ODBC presets | `WHERE` according to the preset | — |
| ksqlDB | `WHERE` before `EMIT CHANGES` | topics (`PRINT`) |
| Cassandra, ScyllaDB, Keyspaces | `WHERE … ALLOW FILTERING` with `fromJson` | `<>`, NOT IN, text (needs a SASI/SAI index), nulls |
| DynamoDB | PartiQL with `begins_with` / `contains` | "ends with" |
| Cosmos DB | case-insensitive `CONTAINS` / `STARTSWITH` / `ENDSWITH` | — |
| Couchbase | SQL++ (`IS VALUED` for nulls) | — |
| OrientDB | `WHERE` with `.left()` / `.right()` / `.indexOf()` | — |
| MongoDB | `find` filter with operators and `$regex` | SQL conditions |
| CouchDB | Mango selector | views, SQL conditions |
| Elasticsearch, OpenSearch | `bool.filter` | SQL conditions |
| Solr | one `fq` per filter | SQL conditions |
| Qdrant | a `filter` of `must` conditions (`match`, `range`, `is_empty`, `has_id`) in the scroll request; NULL is `is_empty`, which also matches empty lists | "contains", "not contains", "starts with" and "ends with" (Qdrant's text match compares whole words, never a substring); SQL conditions; `>` and `<` on text that isn't a number or an RFC 3339 date; ranges on `id` (Qdrant only has `has_id`) |
| Chroma | the `get`'s own filters, all joined with `$and`: `ids` for `id` (equality or a list), `where_document` for `document` (`$contains`, `$not_contains`, and `$regex` for equality, starts with, ends with and empty) and `where` for a metadata key (`$eq`, `$ne`, `$in`, `$nin`, and `$gt`, `$gte`, `$lt`, `$lte` on numbers only); "true or null" is `$ne: false` | "is null" and "is not null" on a metadata key (Chroma has no test for a missing key); "contains" on a metadata value (Chroma finds text inside the document only); anything on the uri, the embedding or a sparse vector; "not equal" and "not in" on `id` (Chroma can't leave ids out); SQL conditions. Each refusal shows its reason |
| Faiss | none: Faiss reads by id and searches by vector, it doesn't filter by values | every filter, over the rows the grid loaded |
| Pinecone | Pinecone's metadata filter in `fetch_by_metadata`; where the server has no such call (Pinecone Local), a query with a fixed vector and the same filter, with a note that says so | "contains" and the other text matches; `>` and `<` on text; filters on `values` and `sparse_values`; the id combined with metadata |
| Milvus | one Milvus expression in the request's `filter`, joined with `and`: `==`, `!=`, `<`…, `like` with `%` for "contains", "starts with" and "ends with", `is null` and `is not null`, `in [...]` and an SQL condition written as Milvus's own expression; a dynamic key is `$meta["key"]` | what Milvus can't compare (a vector, a whole JSON value): the server refuses it with its reason and the grid filters the rows it loaded |
| Ahnlich, Ahnlich AI | the command's `WHERE`: `=`, `!=`, `IN` and `NOT IN` on a field, joined with `AND` (values are text, so a number is compared as its text) | Every other operator ("contains", "starts with", `>`, `<`, "is empty") and SQL conditions: Ahnlich can't compare greater or smaller, find a piece of a text or ask whether an entry has a field, so the reason shows and the grid filters the rows it loaded. The key is a vector: it's found by `GETKEY` or by similarity, never by a condition. A field an entry lacks satisfies `!=` and `NOT IN`, as the server decides. |
| HelixDB | native predicates joined to the label scan, one per column; a date written as text also matches a date-time | SQL conditions (a native query takes none); if the query is no longer the label's own scan, the loaded rows are filtered; tested live on v0.0.19 |
| Weaviate | typed `filters` in the browse's `SEARCH` (gRPC; a `where` in a GraphQL `Get`), one condition per column joined with `And` (`Equal`, `NotEqual`, `GreaterThan`…, `Like` with `*` for contains, starts with and ends with, `ContainsAny`, `ContainsNone`, `IsNull`); a reference column filters by the id it points at | "is empty" (Weaviate doesn't index empty texts); SQL conditions; properties it can't filter (geo coordinates, phone numbers, blobs, objects, references' own values, vectors); `id` by anything but equality or a list; null on a collection that doesn't index the null state (`indexNullState`) |
| InfluxDB 1 (InfluxQL) | regex for text | nulls |
| InfluxDB 2 (Flux) | `filter()` after the pivot | SQL conditions |
| Neo4j, Memgraph, Neptune | `WHERE n.prop …` before the `RETURN` | the grid shows the whole node in one column, so in practice it filters over the loaded rows; SQL conditions |
| Redis, etcd | — | everything: whole keys or prefixes are read and there are no values to filter by |
| Power BI | `FILTER('T', …)` over the driver's own table browse: `==` for equality, `NOT ISBLANK(…) &&` for inequalities and ranges (DAX compares BLANK as 0, the grid's NULL never matches), `CONTAINSSTRING`, `LEFT` / `RIGHT`, `ISBLANK`, `IN { … }` | SQL conditions, and any query that isn't the driver's own browse. Unit tests with fixtures; not tried against a tenant |

SQL conditions ("SQL condition…") cannot be evaluated over the loaded rows:
in the engines that filter in the grid, they are ignored.

**Tested against real servers:** MySQL, Manticore, ClickHouse, Cassandra
5, CouchDB, MongoDB, Neo4j, OrientDB, Solr, InfluxDB 2 and 3, TDengine, IoTDB,
DynamoDB Local, the Spanner emulator, Elasticsearch 8, Qdrant 1.20, Chroma 1.4.4, Pinecone Local, Milvus 2.6, Ahnlich, Ahnlich AI, Weaviate 1.41, Couchbase and Drill.
**Pending verification with a server:** BigQuery (the emulator evaluates
LIKE wrongly), Databricks, Snowflake, Cosmos DB, ksqlDB, Phoenix and the
Hive and Spark ODBC presets.

## Jump by foreign key

In a table's data and in the results of a query on one table, a cell of a
foreign key column offers **Go to referenced row** (also ⌘/Ctrl+click on
the cell): it opens the parent table's data filtered by that key. A cell of
a referenced column (usually the primary key) offers **Rows that reference
it ›**, with one entry per child table and foreign key, which opens that
table filtered by the value. Composite keys filter by all their columns,
and a key with a NULL leads nowhere (the entry is disabled). The other
table opens in the preview tab (or in its own tab, if it is already open)
with the grid's column filters set, so the filter shows in the filter row
and in the filter bar and can be cleared like any other.

In a query's results the jump is offered only when the result maps to the
columns of one table: a plain `SELECT … FROM one_table` (the same reading
as cell editing: no joins, unions, grouping, `DISTINCT` or `WITH`) whose
items are `*` or plain columns, with or without an alias. Expressions, and
a name that could be two columns (`*` plus an alias of the same name), get
no jump; the key's columns all have to be in the result.

There is no driver code of its own: the relations are the foreign keys
`Session::database_schema` reports (the ER diagram's, read once per
database and kept for five minutes) and the jump is the grid's own
filtering (`Driver::filtered_browse`). So it is offered on every engine
whose driver reports foreign keys (`Capabilities::foreign_keys`):
PostgreSQL and its variants with foreign keys, MySQL, MariaDB and their
variants with foreign keys, SQL Server, Azure SQL Database, Babelfish,
Fabric Data Warehouse, Oracle, SQLite, libSQL, DuckDB, Firebird, SAP HANA,
Spanner, Weaviate (its cross-references, to the target's `id`; live on 1.41), HelixDB (an edge label's `$from` and `$to`, to the `$id` of its node label, when it always joins the same two labels; live on v0.0.19), Power BI (its relationships, from the many side to the one), OrientDB (its links), KDB+ (its linked columns, `` `t2$ ``), the
ODBC presets that report them, and
BigQuery, Snowflake and Databricks, whose foreign keys are informational
(declared, not enforced: the jump finds what the data has).

### Engines without the jump

It does not appear where the driver reports no foreign keys:

- **Engines without foreign keys**: Amazon Aurora DSQL, ClickHouse,
  Databend, Apache Doris, StarRocks, VeloDB, SingleStore, CrateDB,
  TDengine, GreptimeDB, Machbase, HeavyDB (OmniSciDB), SQream DB, Ocient,
  Materialize, RisingWave, Timeplus Proton, Apache Ignite 2, Apache Ignite
  3, Archivos dBase (DBF), InfluxDB 1 (InfluxQL), InfluxDB 2 (Flux),
  InfluxDB 3 (SQL), Apache IoTDB, TimechoDB, ksqlDB, LanceDB, Faiss.
- **Greenplum, Apache Cloudberry, Greengage DB**: they accept `REFERENCES`
  but do not keep foreign keys as constraints.
- **Query engines over other sources**: Amazon Athena, Trino, Presto,
  Starburst, Apache Drill, Dremio, Arrow Flight SQL, Apache Calcite
  Avatica, Apache Hive, Cloudera CDP (Hive por HTTP), Apache Impala, Apache
  Kyuubi, Spark Thrift Server, Apache Phoenix, Denodo, Oracle NetSuite
  (SuiteAnalytics Connect): their catalogs do not report foreign keys.
- **Document and search engines**: MongoDB, Amazon DocumentDB, FerretDB,
  Azure Cosmos DB, Couchbase, CouchDB, Elasticsearch, OpenSearch, Open
  Distro for Elasticsearch, Apache Solr, Manticore Search, Qdrant, Chroma, Pinecone, Milvus,
  Ahnlich, Ahnlich AI: references between documents are a convention of the
  application, not something the engine declares.
- **Wide-column and key-value engines**: Apache Cassandra, ScyllaDB,
  Amazon Keyspaces, Amazon DynamoDB, Redis, Valkey, Dragonfly, etcd: no
  relations between tables or keys.
- **Graph engines**: Neo4j, Memgraph, Amazon Neptune. Relationships are
  edges between nodes, not key values in a node's properties, and the grid
  shows a whole node in one column, so there is no cell whose value leads
  to other rows; following relationships is a Cypher / Gremlin query.

### Tested against real servers

`tests/fk_jump.rs` in the PostgreSQL, MySQL and SQL Server driver crates
(`dbine-test-postgres`, `dbine-test-mysql`, `dbine-test-mariadb`,
`dbine-test-sqlserver`): a parent with a composite primary key `(region,
num)` and a child whose foreign key lists the columns in another order than
the table, with a row whose key is NULL. `database_schema` pairs the
columns in order, the parent filtered by a child row's values (as the
engine returned them: PostgreSQL returns some numbers as text) gives its
row, and the child filtered by a parent's key gives the rows that reference
it. `crates/dbine-drivers/tests/fk_jump_support.rs` checks that every
engine without foreign keys is listed here.

## Foreign-key lookup and enum values

Editing a cell of a foreign-key column lists rows of the referenced table to
pick from, and a column with a fixed set of values offers them
([query-editor.md](query-editor.md#picking-a-value-while-editing-a-cell)).
The foreign keys and the values come from `Session::database_schema` (the ER
diagram's, read once per database and kept for five minutes; the values are
`ColumnDef::enum_values`). The rows come from `Session::lookup_rows`: the key
columns and a label column of the referenced table, at most 50 rows ordered
by the key, only those whose label contains the search. The search reaches
the server as a bound parameter where the driver binds one, and otherwise as
the engine's own string literal; a `%`, `_` or `!` in it matches itself. The
table and column names are quoted the engine's way (GoogleSQL's backticks
escape with `\` on BigQuery and Spanner), since they can come from any
client, through a DBine Enterprise gateway too. A label that is one of the
key's columns (a text key with no other text column) is selected once.

The list is offered on every engine with the
[jump by foreign key](#jump-by-foreign-key) whose grid edits cells:
PostgreSQL and its variants with foreign keys, MySQL, MariaDB and their
variants with foreign keys, SQL Server, Azure SQL Database, Babelfish,
Fabric Data Warehouse, Oracle, SQLite, libSQL, DuckDB, Firebird, SAP HANA,
BigQuery, Spanner, Snowflake, Databricks, the ODBC presets that report
foreign keys, Weaviate (a cross-reference's target collection, by `id`),
HelixDB (an edge label's end, by `$id`), OrientDB (a link's target, by
`@rid`) and KDB+ (a linked column's keyed table).

### Search per engine

| Engine | Search |
|---|---|
| PostgreSQL and its variants, Snowflake, DuckDB, Databricks, Vertica (ODBC) | `label ILIKE '%…%' ESCAPE '!'` |
| MySQL, MariaDB and their variants, SQL Server, Azure SQL Database, Babelfish, Fabric Data Warehouse, Oracle, SAP HANA, SQLite, libSQL, the other ODBC presets | `LOWER(label) LIKE LOWER('%…%') ESCAPE '!'`; on SQL Server, Babelfish, Sybase and SQL Anywhere `[` is escaped too. SQLite and libSQL fold only ASCII letters |
| Firebird | `label CONTAINING …`: the engine's own case-insensitive contains, with no wildcards |
| BigQuery, Spanner | GoogleSQL `LOWER(label) LIKE LOWER('%…%')`, its wildcards escaped with `\` |
| Microsoft Access (ODBC) | `LIKE`, the wildcards in brackets, case-insensitive by the engine; not checked live |
| Weaviate | `Like` on the label property, as its tokenization allows (see below) |
| OrientDB | the label lowercased, `indexOf` the search lowercased |
| KDB+ | `(lower label) like "*…*"`, ASCII letters lowercased, the wildcards in brackets |
| HelixDB | `contains`, which is case-sensitive |

The rows are limited the dialect's way: `TOP` (SQL Server, Sybase, SQL
Anywhere, Teradata, Microsoft Access), `FETCH FIRST` (Oracle, Db2), `FIRST`
(Firebird, Informix) or `LIMIT` (the rest). A generic ODBC connection takes
the style its browse uses, from the DBMS name the driver reports.

- **Generic ODBC connections** can't bind the search, so it goes in as a
  string literal written the way the backend the driver names reads strings:
  backslashes escaped on MySQL, MariaDB, Snowflake and Spark/Databricks,
  `N'…'` and `[` escaped on SQL Server and Sybase, as the matching preset
  does elsewhere. For a backend DBine doesn't recognize, the list shows the
  first rows but doesn't search: choose that engine's own connection type to
  search.
- **BigQuery** bills each query, so the list reads a table's first 50 rows
  once and keeps them for five minutes (opening the editor again on that
  table reads nothing), and typing filters those rows in DBine. The server
  is searched only when you choose **Search "…" on the server**, the list's
  last item.
- **OrientDB** names a record attribute (`@rid`, `@class`…) bare and quotes
  every other name; a name with a backslash isn't searched, since OrientDB
  would read it as an escape in a quoted name.
- **Weaviate** searches a text property as its tokenization splits it:
  - `word` (the default): word by word, ignoring case. The search has to be
    letters and digits only: one word or a piece of one.
  - `lowercase` and `whitespace`: word by word, a search without spaces;
    `lowercase` ignores case, `whitespace` doesn't.
  - `field`: the whole value as one piece, case included.

  A search those rules don't allow (spaces, punctuation on a `word` text),
  or one holding `*` or `?` (`Like`'s own wildcards), can't run on the
  server: the list shows that as its error instead of rows.
- **HelixDB** finds only the label's exact case.

### Engines without the lookup

- The [engines without the jump](#engines-without-the-jump) have no list
  either: without foreign keys there is no referenced table to read.
- **Power BI** reports its relationships, but its grid is read-only (it
  generates no update code), so there is no cell editor to show the list in.
- A driver host published before the list, or a DBine Enterprise gateway
  that doesn't forward it yet, answers that it has none: the cell edits with
  a plain input, as before.

### Enum values

| Engine | Source |
|---|---|
| PostgreSQL, CockroachDB, YugabyteDB, the Greenplum family, TimescaleDB, EDB and the other variants with `pg_enum` | `pg_enum`, in the type's order |
| H2 | `INFORMATION_SCHEMA.ENUM_VALUES` |
| MySQL and its variants that read `information_schema` (MariaDB, TiDB, OceanBase, SingleStore…) | the column's `COLUMN_TYPE`: `ENUM(…)`, and `SET(…)` for several values at once |
| ClickHouse | the column's type, `Enum8(…)` and `Enum16(…)`, also inside `Nullable(…)` and `LowCardinality(…)` |
| DuckDB | the column's `ENUM(…)` type, and a named enum type's values from `enum_range` |
| MongoDB (and FerretDB, Amazon DocumentDB) | a `$jsonSchema` validator's `enum` on a top-level field, when all its members are strings; the cell editor reads only the edited collection's definition, not the database's structure (which samples every collection) |
| ODBC presets | the catalog's type text, when it spells `ENUM('…', …)` or `SET('…', …)`, as CUBRID's does; not checked live |

The values keep their declared order. A value can hold commas, quotes,
backslashes or semicolons: the type text is read as the engine quotes it
(`''` or `\'`), and ClickHouse's `= n` is not part of the value.

### Engines without enum values

- **No enum type:** SQL Server, SQLite, Firebird, SAP HANA, Db2, Snowflake,
  BigQuery, Databricks, the Trino family, Cassandra and the other engines
  whose columns can't list their values.
- **Oracle 23ai enumeration domains:** each name stands for a value of its
  own, which a list of values to store doesn't cover.
- **Spanner `ENUM`:** its values live in a proto bundle, not in the column's
  type.
- **`CHECK (x IN (…))`** is never read as an enum: a check can say more
  than a list, and it constrains the value without making the column an
  enumerated type.
- **Arrays of an enum and domains over an enum:** they offer no values.

### Tested against real servers

`tests/lookup.rs` in each driver crate builds a parent table whose label
column is `nom'bre` (`nombre` where a name can't hold a quote: BigQuery,
Spanner, KDB+; `name` and `code` on Weaviate and HelixDB), with a row
holding `a'b"c\d;e%f_g!h[i`, a child with a foreign key to it where the
engine has them, and a parent with a composite key `(region, num)` where the
engine has composite keys. Searching `ARG` finds `Argentina` (and nothing on
HelixDB, whose `contains` tells capitals apart); the quotes, backslash,
semicolon, `%`, `_`, `!` and `[` of a search match themselves; an empty
search gives every row in key order; without a label the search is ignored;
the limit holds; and the composite key gives both columns. Each test drops
what it creates, also when a step fails. The enum tests create a type or
column whose values hold a quote, a comma, a backslash, a semicolon and a
double quote, and read them back from `database_schema`. On SQL Server and
Oracle, `currency(code char(3) PRIMARY KEY, rate decimal)` checks a key
that is its own label: selected once, searched and returned as the label.

- **Checked live:** PostgreSQL, CockroachDB, YugabyteDB, H2, MySQL,
  MariaDB, TiDB, SQL Server, Babelfish, Oracle, SQLite, DuckDB, libSQL,
  Firebird, BigQuery and Spanner (their emulators), Db2 through ODBC,
  ClickHouse and MongoDB (enum values), OrientDB, KDB+, Weaviate and
  HelixDB.
- **Not checked live** (unit tests only): SAP HANA, Snowflake, Databricks,
  OceanBase (its test container doesn't start); the ODBC presets other than
  Db2, among them Microsoft Access, SQL Anywhere, Informix, Teradata and
  Vertica, whose search or row limit differs from Db2's; and CUBRID's
  `ENUM`.

`crates/dbine-drivers/tests/fk_lookup_support.rs` checks that every engine
that reports foreign keys but edits no cells is listed here.

## Sort by column

A click on a column header of a table's data sorts by that column
(ascending, descending, none); Shift+click adds more keys. The sort goes to
the server like the filters (`Driver::sorted_browse`, applied after
`filtered_browse`): the driver adds an `ORDER BY` to its browse query, so
the row limit and the export see the sorted data. When an engine cannot
sort on the server, the UI sorts the rows already loaded (NULLs last) and
says so in a bar, with the reason; the export is not sorted then.

The contract's default covers SQL and CQL: it adds or replaces the
`ORDER BY` after the `WHERE` and before `LIMIT` / `OFFSET` / `FETCH FIRST` /
`ALLOW FILTERING` / `;` (also with `TOP` and `FIRST`), with the dialect's
identifier quotes. It refuses Cosmos DB, Couchbase (N1QL), DynamoDB
(PartiQL), ksqlDB, InfluxQL and IoTDB, whose drivers have to build their
own sort. Other languages (documents, search, key-value, graphs, Flux)
need their own implementation or fall back to the loaded rows.

The results of a query in a query tab sort the loaded rows only, in every
engine; the header arrow shows the order.

| Engine | How it sorts | Status |
|---|---|---|
| PostgreSQL and variants, DSQL, SQLite, libSQL, DuckDB, Trino, Presto, Athena, SAP HANA, Flight SQL, Dremio, Snowflake, Phoenix | `ORDER BY "…"` after the filter's `WHERE` and before `LIMIT` (contract default) | done; tested live on PostgreSQL, CockroachDB, DSQL (against PostgreSQL), SQLite, libSQL, DuckDB, Trino, Presto, Flight SQL, Dremio and Phoenix; Athena, SAP HANA and Snowflake with unit tests (no container) |
| Firebird | `SELECT FIRST n … ORDER BY "…"` (contract default) | done; tested live |
| SQL Server, Azure SQL, Fabric, Babelfish | `SELECT TOP (n) … ORDER BY […]` (contract default): `TOP` takes the first rows of the order | done; tested live on SQL Server and Babelfish |
| Oracle | `ORDER BY "…"` before `FETCH FIRST n ROWS ONLY` (contract default) | done; tested live |
| MySQL and variants, Drill, Spanner, Databricks | `` ORDER BY `…` `` (contract default; Databricks its own, for the case below) | done; tested live on MySQL, MariaDB, TiDB, Drill and Spanner (the emulator; Spanner names can't have spaces, so mixed case only) |
| ClickHouse, Timeplus | its own: `` ORDER BY `…` `` with ClickHouse's backslash escapes in names (the shared backtick quoting only doubles `` ` ``), also on `FROM table(stream)` | done; tested live on ClickHouse |
| BigQuery | its own: `` ORDER BY `…` `` with GoogleSQL's backslash escapes in names | done; tested live on bigquery-emulator |
| ODBC presets | its own: the preset's quotes, or for the generic preset the ones the ODBC driver gave the browse query (the dialect alone would put `"` on a MySQL or Access source); before `FETCH FIRST` / `LIMIT`, after `TOP n` / `FIRST n` | done; unit tests per preset (no container) |
| TDengine | `ORDER BY` with backquotes (contract default), by any column or tag, on tables and supertables | yes |
| InfluxDB 3 | `ORDER BY` in place of the browse query's `ORDER BY time DESC` | yes |
| Cassandra, ScyllaDB, Keyspaces | Loaded rows. CQL orders only by clustering columns, and only with the whole partition key fixed in the `WHERE`; a table's browse fixes none, and the sort doesn't know which columns are keys | no |
| IoTDB (1.x and 2.x, tree model) | `ORDER BY` on `time` and the device's measurements (IoTDB 1.1 and later), in place of the browse query's `ORDER BY time DESC` | yes |
| InfluxDB 1 (InfluxQL) | `ORDER BY time ASC` / `DESC` only: InfluxQL orders by nothing else, so a sort by another column (or by time plus another) uses the loaded rows | time only |
| ksqlDB | Loaded rows. ksqlDB has no `ORDER BY`: push and pull queries return the events as they arrive | no |
| DynamoDB | Loaded rows. PartiQL orders only by the sort key and only with the partition key fixed (a Query); a table's browse is a Scan, which comes back in no order | no |
| InfluxDB 2 (Flux) | `sort(columns: [...], desc:)` after the pivot and before the last `limit()` (the per-series `limit()` before the pivot goes, as with a filter). Flux sorts every key in one direction: mixed directions use the loaded rows | yes |
| Neo4j, Memgraph, Neptune | `ORDER BY n.prop` between `RETURN` and `LIMIT`, by the node's or relationship's properties; the column holding the whole element uses the loaded rows | yes |
| Redis, etcd | Loaded rows. Key-value stores: a key listing has no server-side order by a column | no |
| Cosmos DB | `ORDER BY c["field"]`, one key only: an `ORDER BY` of several properties needs a composite index for exactly those properties and directions, which the driver can't see, so more than one key sorts the loaded rows | yes (one key) |
| Couchbase | `` ORDER BY d.`field` `` (`META(d).id` for `_id`), backtick-quoted, after the `WHERE` and before the `LIMIT` | yes |
| MongoDB, FerretDB, DocumentDB | `.sort({ "a": 1, "b": -1 })` chained to the `find` before its `.limit(n)`. A column name with a `.` (a path for the server) or starting with `$` is refused | yes |
| Elasticsearch, OpenSearch | a `sort` array in the search body. The driver can't see the mapping when it builds the sort: a `text` field without `fielddata` (and a `nested` one) is rejected by the server; DBine then loads the data unsorted and sorts the loaded rows, showing the server's reason. Elasticsearch 8 can't sort by `_id`: refused there | yes (not `text` fields) |
| Solr | the `sort=a asc,b desc` parameter. Sort syntax can't quote a name: only names of letters, digits, `_`, `.` and `-` go to the server. A tokenized or multi-valued text field (schemaless guessing makes strings `text_general`) is rejected by the server, as the driver can't see the schema; DBine then sorts the loaded rows, showing the server's reason | yes (not text fields) |
| Qdrant | `order_by` in the scroll request, on one payload field that has a range index (`integer`, `float` or `datetime`). It can't go with an offset, and there is only one key: more than one key, `id` descending, and a field without a range index (the server refuses it when the request runs, and DBine shows the reason) use the loaded rows. `id` ascending is the browse's own order | one key; tested live on 1.20.2 |
| Chroma | none: `get` has no order, so every sort is refused with its reason and the grid sorts the loaded rows | tested live on 1.4.4 |
| Faiss | none: a search ranks by distance, and nothing else is ordered, so every sort is refused with its reason and the grid sorts the loaded rows | refused with its reason |
| Pinecone | The list goes by id, ascending (Pinecone's own order), so that order leaves the browse as it is. Pinecone sorts by nothing else: any other column uses the loaded rows | id only |
| Milvus | `orderByFields` (`"field:asc"`, `"field:desc"`) in the query, on scalar fields, only on Milvus 3.0 and later. On 2.x, and for a field the server can't sort (a vector or a JSON field), the loaded rows are used | several keys; the refusal on 2.6.27 and the server's sort on 3.0.6 |
| Ahnlich, Ahnlich AI | none: the grid sorts the rows it loaded. Ahnlich returns entries in its own order (`LISTSTOREENTRIES` by an internal id, `GETSIMN` by similarity) and has no other | loaded rows; tested live |
| HelixDB | `order_by` or `order_by_multiple` right above the label scan, under the limit | if the query is no longer the label's own scan, the loaded rows are sorted; tested live on v0.0.19 |
| Weaviate | the `sortBy` of the browse's `SEARCH` (gRPC; the `sort` argument of a GraphQL `Get`), by one or more properties (`_id` for the id) | text, number, date, boolean and UUID properties and `id`; the loaded rows are sorted for lists, geo coordinates, phone numbers, blobs, objects, references and vectors, and for a similarity search or a cursor read, which Weaviate doesn't sort; tested live on 1.41 |
| CouchDB | only by `_id`, with the `_all_docs` index (`"_id": {"$gt": null}` joined to the selector). Any other field needs a Mango index over it, and views come sorted by their key: the loaded rows | `_id` only |
| OrientDB | `ORDER BY` with backquotes (contract default); not tested against a server | yes |
| Power BI | its own: `TOPN(n, FILTER(…), 'T'[c1], DESC, 'T'[c2], ASC)` plus `ORDER BY` (the `ASC`/`DESC` are always written: `TOPN`'s default order is descending) | yes; unit tests with fixtures, not tried against a tenant |

ClickHouse, BigQuery, Databricks and the Hive, Impala and Spark ODBC
presets write a quote inside a string literal as `\'`, which the
contract's clause finder doesn't know. With a filter whose value has a
quote (or ends in a backslash) they don't sort on the server, so the
`ORDER BY` never lands after the `LIMIT`: the UI sorts the loaded rows and
says so.

## Cell editing (update code)

When you edit cells in the results grid, DBine generates the code that applies
the change. **It does not run it**: it adds it to the query or opens it in a
new one (`Driver::update_script`).

- **Which results can be edited:**
  - an object's data tab;
  - a query that reads from a single table (no JOIN, APPLY, LATERAL, UNION,
    GROUP BY, PIVOT, MATCH_RECOGNIZE or WITH, and not a function's rows such
    as `FROM f(1)`). A table named without its schema is edited only when
    one schema has a table of that name: DBine doesn't know the session's
    default schema, so with two (`dbo.orders` and `archive.orders`) it asks
    for the schema in the query;
  - in MongoDB, a `db.<collection>.find(…)`.
- **Which query a result is, in a script with several:**
  - On engines that run a script statement by statement, the one that
    starts where the run placed the result (each result carries its
    statement's place), never the n-th query of the script, which a failed
    statement or a procedure's rows would make another table. MongoDB's and
    Weaviate's drivers place their statements the same way.
  - A script the engine runs whole without placing its results
    (Snowflake, BigQuery) is edited only when it's that one statement: with
    several, the engine may show only some results (BigQuery shows only the
    last one past 50 child jobs), and none says whose it is.
  - In a batch (SQL Server, SAP ASE and the ODBC presets that run a script
    batch by batch, up to each `GO`), only the first result can be edited,
    and only when the first statement is a plain query: `SELECT`, or `WITH … SELECT`, without `INTO` or a variable
    assigned, with nothing before it, and the run had no error. Nothing
    runs before that statement and a `SELECT` fires no trigger, so the
    first result set is its; whatever follows only adds later results,
    which the grid doesn't edit: it says it can't tell which query each
    one was. Its key also has to be one of that query's own columns. So a
    batch that starts with `SET NOCOUNT ON;`, a `DECLARE` or any other
    statement edits none of its results: put the query in a batch of its
    own (after a `GO`), or run it alone. Queries separated by `GO` are
    each the first of their batch.
  - A named result's tab follows the same rules over its statement's text.
- **Which row is updated:**
  - by the primary key, which has to be in the result;
  - if the table has no key, by all columns, and the UI warns about it.

Shape of the code per engine:

| Engine | Generated code |
|---|---|
| SQL (all relational and analytical engines with UPDATE) | `UPDATE … SET … WHERE <key>;` with each engine's quotes and literals (`N'…'` in SQL Server, typed literals in Trino, etc.) |
| ClickHouse | `ALTER TABLE … UPDATE … WHERE …;` (mutation) |
| Timeplus | `ALTER STREAM … UPDATE …` (ClickHouse syntax, untested against a server) |
| Phoenix | `UPSERT INTO … (key, columns) VALUES (…);` |
| TDengine | `INSERT` with the same timestamp, which overwrites the row |
| IoTDB | `INSERT` at the same `Time`; for a NULL, `DELETE` of the point |
| ksqlDB (tables) | `INSERT` with the whole row: replaces the key's value |
| MongoDB | `db.getCollection(…).updateOne({ _id }, { $set: {…} })` |
| CouchDB | an update function (`_design/dbine_update`) and a `PUT …/_update/set/<id>` per document; it does not need `_rev` |
| Couchbase | `UPDATE … USE KEYS … SET …` |
| Cosmos DB | `UPDATE "c" SET {…} WHERE {"id": …}`, a DBine-specific statement that merges the fields and saves with an `_etag` check |
| DynamoDB | PartiQL `UPDATE … SET … REMOVE … WHERE <key>` |
| Elasticsearch / OpenSearch | `POST /<index>/_update/<id>`; on data streams, `_update_by_query` |
| Solr | atomic update `{"id": …, "field": {"set": …}}` |
| Qdrant | `set_payload` and `update_vectors` by point id; a vector set to null is deleted from the point (`points/vectors/delete`) |
| Chroma | `add`, `update` and `delete` by record id (`POST /collections/<c>/add`, `update` and `delete`): `update` changes the given metadata keys (one set to null is removed) and replaces the document, the uri and the embedding |
| Pinecone | `vectors/upsert` for an insert and `vectors/update` by id; a key set to null rewrites the record without it |
| LanceDB | `INSERT … VALUES`, `UPDATE … SET … WHERE` and `DELETE … WHERE` by key; a vector is an array literal (`[0.1, 0.2]`) that LanceDB casts to the column's fixed-size list, a binary `X'…'` and a struct `named_struct(…)` |
| Faiss | `add`, `update` and `remove_ids` commands of the console, with a JSON body (a vector is an array of numbers); the Faiss id is the key |
| Milvus | `entities/upsert` with `partialUpdate` by primary key (only the fields given change; Milvus 2.6 and later) and `entities/delete` by key |
| Ahnlich | `SET` of the whole row with the change (a field set to null is removed, because Ahnlich replaces an entry's value whole); a changed vector is a `SET` of the new key and a `DELKEY` of the old one; a delete is `DELKEY` by the vector |
| Ahnlich AI | `DELKEY` of the entry by its original input, then `SET` of it whole (the key, maybe a new one, with every field); a delete is `DELKEY` by key |
| HelixDB | native writes by `$id`: `add_n` / `add_e` for new rows, `set_property` and `remove_property` for changes, `drop` for deletes |
| Weaviate | `PATCH /v1/objects/<Collection>/<id>` with the properties and vectors that changed (the rest stay); a property set to null is removed |
| Redis / Valkey / Dragonfly | `HSET`/`HDEL`, `ZADD`/`ZREM` or an `EVAL` depending on the key's type |
| etcd | `put` (and `del` + `put` if the key changes) |
| Cassandra / ScyllaDB / Keyspaces | `UPDATE … SET … = fromJson(…) WHERE <primary key>;` |
| Neo4j / Memgraph / Neptune | `MATCH … SET n.prop = …` |
| OrientDB | `UPDATE Class SET … WHERE @rid = …` |

**Not supported:**

| Engine | Reason |
|---|---|
| InfluxDB 1/2/3 | Rewriting a point is a line protocol write, which neither Flux, nor InfluxQL, nor v3's (read-only) SQL can express |
| Apache Drill | It has no UPDATE: tables are only recreated with CTAS |
| GreptimeDB | It has no UPDATE: a row is replaced by inserting it again in full |
| NetSuite (ODBC) | SuiteAnalytics Connect is read-only |
| ksqlDB (streams) | Streams only accept appending events |
| Redis streams | Stream entries cannot be modified |
| CouchDB views | They are computed results, not documents |
| Power BI | A model has no row API (see [Power BI](#power-bi-semantic-models)): only deprecated push datasets take rows through REST |

**Cases the engine rejects even though the code is generated:**

- Manticore does not accept assigning NULL.
- Cloud Spanner, Solr, TDengine and IoTDB need the full key.
- Phoenix does not allow changing the key.
- Ahnlich identifies an entry by its vector, the `key` column: the grid edits and deletes by it, matched on the exact `float32` numbers (a rule only engines that key rows by their vector get; a pgvector primary key that is a vector is still refused). Editing the vector writes a new entry and deletes the old one. Ahnlich AI deletes by the original input and needs the store to keep it (`STOREORIGINAL`).
- Qdrant does not change a point's id: the grid refuses it and says to insert the point with the new id and delete the original. `set_payload` with a null removes the key, which the grid shows as null again.
- Chroma does not change a record's id, empties no document, uri or embedding (it can't remove those) and writes no `distance` (it comes from the query and isn't stored): the grid refuses each, with the reason. An insert needs an embedding; a row without one is refused. Chroma's `add` skips an id it already has instead of overwriting it.
- Pinecone does not change a record's id, and a dense index doesn't take a record left without its vector: the grid refuses both and says why. To change an id, insert the record with the new id and delete the original. Setting a metadata key to null rewrites the record without that key, which the grid shows as null again.
- Milvus does not change an entity's primary key: the grid refuses it and says to insert the entity with the new key and delete the original.
- HelixDB numbers each new element itself, so an insert leaves `$id` out, and an edge needs `$from` and `$to`, the ids of nodes that exist. The grid refuses a change to `$id`, `$label`, `$from` or `$to` and says how to do it (a label is fixed when the element is created and an edge can't move to other nodes).
- Weaviate does not change an object's id either: the grid refuses it and says to insert the object with the new id and delete the original. A property set to null is removed, which the grid shows as null again. A vector can't be removed from an object (Weaviate keeps it): the grid refuses a null vector with the reason. An integer id is the UUID that holds it (`1` is `00000000-0000-0000-0000-000000000001`).
- On OrientDB's `@` attributes and on etcd's revision and lease columns, the
  driver does not generate the change and explains why.
- Some engines only update certain table types: Hive the ACID ones, Impala
  the Kudu ones, and StarRocks and Doris the primary-key ones. There the code
  is generated anyway and the engine raises the error when it runs.

### Deleting rows

Right click on a row (or on several selected ones), or Delete/Backspace on
the selected rows, marks them for deletion: they show struck through and the
same item turns into "Restore row". Edits to a marked row do not count.
"Save" shows a single script with the deletes and the updates, in the
engine's language (`Driver::delete_script`, the same one used by data
comparison), and nothing runs without that click.

- **Which row is deleted:** by the primary key; with no key, by all the
  columns, with the same warning as when editing. Binary or long columns
  (BLOB, bytea, CLOB, XML, geometries…) are left out of that WHERE because
  their value cannot be compared; if the primary key has one of those values,
  the row cannot be deleted from the grid. A NULL in the key goes as
  `IS NULL`.
- **Order:** deletes first and then updates. Rows do not overlap (a marked
  row loses its edits), and deleting first prevents an UPDATE from leaving a
  row equal to another one that was about to be deleted (with no key, the
  DELETE would take both) or from colliding with a unique value that is about
  to disappear.
- The same rules as for editing apply: read-only connections and non-editable
  results.

Engines that do not delete rows (the item shows disabled with the reason):

| Engine | Reason |
|---|---|
| Apache Drill | It has no DELETE: tables are only recreated with CTAS |
| ksqlDB | It has no DELETE: a table row is deleted with a tombstone written directly to the Kafka topic, and streams only accept appending events |
| InfluxDB 2 (Flux) | Flux does not delete points: they are deleted with the `/api/v2/delete` API, by time range and predicate on the tags |
| InfluxDB 3 (SQL) | Its SQL is read-only and does not delete individual points |
| Power BI | A model has no row API, so there are no rows to delete from DBine |
| NetSuite (ODBC) | SuiteAnalytics Connect is read-only |

**Cases the engine rejects per row** (the reason shows in the changes bar):
Manticore with a NULL key; TDengine needs the timestamp as the only key (and
`tbname` on a supertable); Solr, Elasticsearch, Qdrant, Chroma, Milvus, Weaviate, CouchDB, Cassandra, Cosmos DB
and DynamoDB need the key or the full document id (in Qdrant and Chroma, the record's `id`; in Weaviate, the object's; in Milvus, the primary key; in Ahnlich, the vector; Pinecone needs the record's id, `_id` in a document index).

**A compound `_id`** (a document, on MongoDB, Amazon DocumentDB, FerretDB and
Cosmos DB for MongoDB): its cell shows it as every nested value, relaxed
JSON (an ObjectId as its hex, a date as text), which can't find the
document back. So a `find` also gives each row's exact `_id` apart from
the cells (`row_keys`), in MongoDB Extended JSON (`{"$oid": "…"}`,
`{"$date": "…"}`) and in the document's field order, and the edit, the
delete and the value viewer find the document by that, never by the
cell's text: a string `_id` that only reads like one (`'{"a":1}'`) stays a
string. Only a `find` whose projection keeps `_id` as stored gives them (no
projection, `_id: 1`, or only other fields): one that trims it
(`"_id.a": 1`), computes it or leaves it out, and an `aggregate`, give
none, and their rows' keys are the cells' text, which finds no document
rather than another one. They're never shown, exported or stored: a result
read back from the results store has none. A document with numeric field
names is refused, with the reason (JavaScript moves them first, and
MongoDB compares a document's fields in order). The other document engines
key rows by a string id (CouchDB's and Elasticsearch's `_id`, Couchbase's
document key, Cosmos DB's `id`) or by scalar key attributes (DynamoDB), so
a key there is never a document. Whatever the client sends, the edit and
delete code take only field names and literal values in the key, and a key
at all: a `$` or dotted name (an operator, `$where`) is refused at any
depth, except Extended JSON wrappers of the exact shapes above, and only
inside a document.

### Adding rows and documents

The "Add row" button in the results bar, or the item of the same name in the
context menu, adds a new row at the end of the grid. Its row number shows "+"
and the row is highlighted. Cells that are not touched show "(default)" and
are left out of the INSERT, so the column takes its default value or the
engine generates it (identity, auto-increment, MongoDB's `_id`). "Set NULL"
puts an explicit NULL. "Remove the new row", or Delete with the row selected,
discards it outright.

Document engines (MongoDB and its compatibles, such as FerretDB, Amazon
DocumentDB or Cosmos DB for MongoDB, plus CouchDB, Elasticsearch/OpenSearch
and Solr) show "Add document". It opens a JSON editor with the result's
fields already loaded: an object adds one document and an array adds several.
It also works on an empty collection, which has no columns in the grid. Any
engine whose result has no columns gets the same dialog, titled "Add row".

The code for the new rows goes together with the pending changes, in the same
bar as the edits and the deletes. "Save" shows the full script and runs it
only with that click; "Add to the query" sends it to a query. It is in each
engine's insert language, the same one used by copy and import: `INSERT` in
SQL engines, `insertMany`, `_bulk`, Redis commands, Cypher `CREATE`, etc.

- **Order:** DELETEs first, then UPDATEs and INSERTs last.
- **Batches:** rows that set the same columns go in a single INSERT.
- **Explicit identity:** if a new row sets an identity column, the SQL Server
  script wraps it in `SET IDENTITY_INSERT … ON/OFF`, and PostgreSQL moves the
  sequence past the inserted value.
- **IoTDB:** the new row needs the Time column.
- The same rules as for editing apply: read-only connections behave the same
  as with cell editing.

Engines that do not add rows (the button shows disabled and the tooltip gives
the reason):

| Engine | Reason |
|---|---|
| Apache Drill | It has no INSERT: tables are only recreated with CTAS |
| InfluxDB 1 / 2 / 3 | Points are written with line protocol, and no query language of the engine expresses it |
| Power BI | A model has no row API, so there are no rows to add from DBine |

## Delete preview

When rows marked for deletion in the grid are saved, the dialog shows what
the foreign keys that point at them will do (`CASCADE`, `SET NULL`, `SET
DEFAULT`, or the rows that make the delete fail), counted before anything
runs: [delete-preview.md](delete-preview.md). There is no driver code of its
own: the keys are those `Session::database_schema` reports (the foreign-key
jump's copy), each count is a `SELECT COUNT(*)` with nested `EXISTS` on a
read-only session (`Session::run_read_only` where the engine enforces the
read), and the deleted rows are matched by the `WHERE` of the driver's own
`DELETE`. A driver opts in with `Capabilities::enforced_foreign_keys`: the
engine enforces the keys it reports, with their `ON DELETE` rule.

It is offered on PostgreSQL and its variants that enforce foreign keys
(CockroachDB, YugabyteDB, TimescaleDB, AlloyDB, Cloud SQL, Aurora
PostgreSQL, EDB, Fujitsu Enterprise Postgres, Kingbase, openGauss, H2),
MySQL, MariaDB, Amazon Aurora MySQL, Cloud SQL for MySQL (both InnoDB,
the same keys as MySQL), TiDB, OceanBase, SQL Server, Azure SQL Database, Babelfish,
Oracle, SQLite, libSQL, DuckDB, Firebird, SAP HANA, Spanner and the ODBC
presets Db2 (LUW, for i, z/OS), SAP ASE, SQL Anywhere, Informix, GBase 8s,
Exasol, Altibase, CUBRID, Dameng, MonetDB, Ingres, Mimer SQL, InterSystems
IRIS, Caché, OpenEdge, Actian Zen and MaxDB.

What each engine adds of its own (native reads of the connection's state):

- **SQLite, libSQL**: `PRAGMA foreign_keys`; off, the dialog says the delete
  takes nothing with it and nothing blocks it.
- **MySQL family**: `@@foreign_key_checks`, the same.

  Both are read on the preview's own connection: what a new connection gets,
  not a setting changed in an editor tab.
- **SQL Server**: keys disabled with `NOCHECK` (`sys.foreign_keys.is_disabled`)
  act on nothing and are left out.
- **Oracle**: `DISABLED` constraints (`all_constraints.status`), the same.
- **Db2 (LUW)**: `NOT ENFORCED` keys (`SYSCAT.TABCONST.ENFORCED`), the same.
- **Spanner**: `NOT ENFORCED` keys (`INFORMATION_SCHEMA.TABLE_CONSTRAINTS`),
  the same.
- **DuckDB, SAP ASE, Exasol**: no `ON DELETE CASCADE`; their keys only
  refuse the delete, so the preview shows the rows that block it.

### Engines without the preview

- **Informational keys** (declared, never checked: a delete neither
  cascades nor fails by them): Snowflake, Google BigQuery, Databricks SQL,
  Azure Databricks, Amazon Redshift, Yellowbrick, Microsoft Fabric Data
  Warehouse (only `NOT ENFORCED` keys), Vertica, IBM Netezza, NuoDB.
- **Enforced and unenforced keys look alike through ODBC**: Teradata (soft
  referential integrity, `WITH NO CHECK OPTION`), OpenLink Virtuoso and
  Microsoft Access; a generic ODBC source (ODBC (genérico)), whose engine is
  unknown.
- **Relations that are not keys with a delete rule**: Power BI (a model's
  relationships; the engine is read-only), Weaviate (cross-references),
  HelixDB (edges), OrientDB (links), KDB+ (linked columns): deleting a row
  doesn't act on what points at it.
- **Engines without foreign keys**: those listed under
  [Engines without the jump](#engines-without-the-jump), and the MySQL
  variants without them (SingleStore, StarRocks, Apache Doris, VeloDB,
  Databend, Manticore Search, GreptimeDB).

### Tested against real servers

`src-tauri/src/commands/delete_preview_live_tests.rs`: a parent with a
child (`CASCADE`), a grandchild under it (`CASCADE`) and another (`NO
ACTION`), a `SET NULL` child and a `NO ACTION` child. The preview gives
every table's count and rule, the server refuses the delete the preview said
would fail, and once the blocking rows are gone the real delete does what
the preview said (rows deleted, keys set to NULL). Each test drops what it
created. Run live: SQLite and DuckDB always (DuckDB with its keys that only
refuse, and SQLite also with `PRAGMA foreign_keys` off); PostgreSQL,
CockroachDB, MySQL, MariaDB, SQL Server, Oracle, Firebird and Db2 (LUW,
through ODBC) with `--ignored` against the `dbine-test-*` containers;
Aurora MySQL and Cloud SQL for MySQL against the MySQL container standing in
for them. A unit test (`delete_preview_support.rs`) keeps the managed MySQL
and PostgreSQL products (Aurora, Cloud SQL, AlloyDB, EDB, Fujitsu,
TimescaleDB, YugabyteDB) offering the preview; RDS and Azure Database for
MySQL and PostgreSQL connect with the MySQL and PostgreSQL drivers
themselves. The
others (the rest of the PostgreSQL and MySQL variants, libSQL, SAP HANA,
Spanner and the other ODBC presets) share the same code and are covered by
the unit tests in `delete_preview_tests.rs`, not by a real server.

## JSON tree view

The "{ }" button in the results bar, next to table and chart, shows the
result as a tree: one node per row (a document), with its fields below and
nested objects and arrays down to the last level. It is available in all
engines: in document engines the nested fields arrive as JSON and are
expanded, and in SQL engines `json` / `jsonb` columns are expanded (and any
text that is a JSON object or array). In document engines DBine remembers
the last view chosen, table or tree.

- **Large results:** only the visible nodes are drawn and a node's children
  are built when it is opened. Arrays of more than 100 elements open in
  groups (`[0 … 99]`, `[100 … 199]`…). "Expand all" stops at 20,000 visible
  nodes and says so.
- **Types:** each field shows its type (String, Int, Double, Boolean, Null,
  Object, Array, ObjectId, Date). At the first level it comes from the
  column's type; at nested levels, from the shape of the value.
- **Search** in keys and values: only the documents with matches remain,
  opened down to each one and highlighted; Enter and ⇧Enter step through the
  matches.
- **Keyboard:** arrows to move, → opens and ← closes or goes up to the
  parent, ⌘C copies the value.
- **Context menu:** copy the value, the path (`customer.contact.email`) or
  the whole document as JSON, see the full value, expand everything below
  and, on first-level fields, filter the data by that value.
- **Editing**, with the same rules as the grid and sharing its pending
  changes: double click, Enter, F2 or starting to type edits a value, nested
  ones too; "Edit as JSON…" replaces an object or an array; "Remove this
  field" removes a field or a nested element; Delete marks the document for
  deletion. A number stays a number and a boolean, a boolean. `_id` cannot
  be edited.
- **How a nested change is saved:** the whole first-level field is rewritten
  (for example, `customer` with its new `contact.email`), so each engine's
  update code applies it the same way. In document engines it goes as an
  object, also when the field is edited from the table.

## Value viewer

The value viewer ([query-editor.md](query-editor.md#value-viewer)) shows a
cell as text, a JSON tree, indented XML, hex or an image on every engine.
Two things depend on the engine:

- **Whole values** (`Session::cell_value`): a value the grid shows cut (a
  binary past 1 KiB, a long text some engines cut) is read again whole by
  its row's primary or unique key, once, on a read-only session of its own,
  up to the viewer's limit (64 MiB by default, 1–128 MiB). A key that
  matches more than one row is an error, never another row's value; no row
  with that key is "not found", and the viewer shows the grid's value.
- **Loading a file into a binary column** (`Driver::writes_binary_hex`):
  **Load from file…** puts a file's bytes in a binary cell as a whole `0x…`,
  and the change code writes it as those bytes. Text columns take a file's
  UTF-8 text on every engine that edits cells.

`crates/dbine-drivers/tests/value_viewer_support.rs` checks that every
engine is in the lists below.

### Whole values

Each SQL and CQL engine runs `SELECT <column> FROM <table> WHERE <key>`
(`dbine_driver::cell`), with the key's values bound where the driver binds
and written with its update code's own literals elsewhere; the others read
by key in their own language. Cells are converted whole up to the limit,
and a value past it comes back cut there and says so.

| Engine | How it's read | Checked live |
|---|---|---|
| SQLite | Bound. | Yes (a temporary database, in the unit tests) |
| libSQL / Turso | The update script's literals. | Yes |
| MySQL, MariaDB, Amazon Aurora MySQL, Cloud SQL para MySQL, TiDB, SingleStore, OceanBase (MySQL), Apache Doris, VeloDB, StarRocks, Databend, GreptimeDB, Manticore Search | Bound where the variant binds, the update script's literals elsewhere; a key that holds bytes as `X'…'` (bytes don't bind as text). | MySQL, MariaDB |
| SQL Server, Azure SQL Database, Microsoft Fabric Data Warehouse, Babelfish for PostgreSQL | Bound; a key that holds bytes (a `binary(16)` id) as its `0x…` literal. | SQL Server |
| Oracle, Oracle Autonomous Database | Bound; a key part whose type takes no conversion from text (a `RAW` id, a `DATE`) as its typed literal. The 64 Ki CLOB cap and the BLOB's 1 KiB cut lift up to the viewer's limit. | Oracle |
| Amazon Aurora DSQL | The update script's literals; a `bytea` key by its bytes. | Yes |
| DuckDB | The update script's literals. Not Archivos CSV / Parquet / JSON (see below). | Yes |
| Firebird | The bare table name (no schemas, as its update script) and its literals; the BLOB is converted under the limit on the connection's thread. | Yes |
| SAP HANA | The update script's literals; a LOB is read one byte past the limit, not whole. | Unit tests |
| The ODBC presets: IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS, Teradata, Vertica, SAP ASE (Sybase), SAP SQL Anywhere, Apache Hive, Cloudera CDP (Hive por HTTP), Spark Thrift Server, Apache Kyuubi, Apache Impala, Apache Ignite 2, Apache Ignite 3, Mimer SQL, IBM Netezza, Actian Ingres, SAP MaxDB, CUBRID, NuoDB, Altibase, Dameng (DM), OpenLink Virtuoso, InterSystems IRIS, InterSystems Caché, Progress OpenEdge, Actian Zen (Pervasive PSQL), Ocient, Machbase, MonetDB, IBM Informix, GBase 8s, Exasol, SQream DB, HeavyDB (OmniSciDB), Archivos dBase (DBF), Microsoft Access, Oracle NetSuite (SuiteAnalytics Connect) and ODBC (genérico) | Quoted as the preset quotes, the key as its typed literals (a binary key by its bytes); a binary or text value is read one chunk past the limit, not whole. | Unit tests |
| Snowflake | The update script's literals, backslashes escaped. | Unit tests |
| Databricks SQL, Azure Databricks | The update script's literals, backslashes escaped. | Unit tests |
| Google Cloud Spanner | The update script's literals. | The emulator |
| Arrow Flight SQL | The update script's literals. | GizmoSQL |
| Apache Phoenix, Apache Calcite Avatica | The update script's literals (Phoenix's double a backslash: its lexer reads escapes). | Phoenix |
| TDengine | By the row's timestamp, with the update script's literals. | Yes |
| LanceDB | The update script's typed literals. | Yes |
| Amazon DynamoDB | A PartiQL `SELECT` of the attribute by the item's key; no item, or an item without the attribute, is not found. | DynamoDB Local |
| Apache Cassandra, ScyllaDB, Amazon Keyspaces | By the primary key, with the typed update script's `fromJson(…)` literals (a `uuid` or `blob` key by its type); a key part that is null reads nothing, since CQL has no `IS NULL` on a key. | Cassandra, ScyllaDB |
| MongoDB, Amazon DocumentDB, FerretDB | `find(<key filter>, { <field>: 1 }).limit(2)`, with the filter edits and deletes use; a field whose name has `.` or starts with `$` isn't read alone, and a key with such a name at any depth (an operator, `$where`) is refused, while a compound `_id` matches as the document the `find` gave as the row's exact key (see [Deleting rows](#deleting-rows)). Only first-level fields: a value inside another field shows as the grid has it. | MongoDB, FerretDB |
| Redis, Valkey, Dragonfly | `HGET` for a hash's field and `XRANGE <id> <id>` for a stream's entry. A string's, list's, set's, sorted set's or vector set's rows have no key of their own, and a search index's results are read by opening the document's key: those show the grid's value. | Redis |
| etcd | `get <key>`. | Yes |
| Ahnlich, Ahnlich AI | `GETKEY`, with the key as `DELKEY` writes it (DB and AI stores). | Ahnlich |
| KDB+ | `select <column> from <table> where <key>`. | Unit tests |

Every driver also has a test that its statement quotes hostile table,
column and key names and escapes the key's values.

### Engines without whole-value reads

- **Values arrive whole:** the grid doesn't cut them, so there's nothing to
  read again.
  - The PostgreSQL family, whose `bytea` comes whole as `\x…`: PostgreSQL,
    AlloyDB para PostgreSQL, Amazon Aurora PostgreSQL, Cloud SQL para
    PostgreSQL, Apache Cloudberry, CockroachDB, EDB Postgres Advanced
    Server, Fujitsu Enterprise Postgres, Greengage DB, Greenplum, H2
    (servidor PostgreSQL), KingbaseES, Materialize, openGauss, Amazon
    Redshift, RisingWave, TimescaleDB, YugabyteDB, CrateDB, Denodo and
    Yellowbrick.
  - ClickHouse and Timeplus Proton; Apache IoTDB and TimechoDB; ksqlDB;
    OrientDB; Couchbase; Azure Cosmos DB; Elasticsearch, OpenSearch and
    Open Distro for Elasticsearch; Apache Solr; CouchDB; Qdrant; Chroma;
    Pinecone; Milvus; Weaviate; Faiss; HelixDB; InfluxDB 1 (InfluxQL),
    InfluxDB 2 (Flux) and InfluxDB 3 (SQL).
- **Rows have no key DBine reads:** Amazon Athena, Google BigQuery, Apache
  Drill, Dremio, Trino, Presto and Starburst (their tables declare no
  primary or unique key DBine can rely on); Neo4j, Memgraph and Amazon
  Neptune (a result's values come from a Cypher query, not from a table's
  row); Power BI (a semantic model's query results have no row key); and
  Archivos CSV / Parquet / JSON (each file is a view, without a key). A
  binary value these grids cut at 1 KiB shows as the grid has it, and the
  viewer says why.
- **Redis kinds without a row key:** a string's, list's, set's, sorted
  set's or vector set's rows (Redis reads a hash's fields and a stream's
  entries whole, above).

### Loading a file into a binary column

| Engine | How the bytes are written |
|---|---|
| SQLite, libSQL / Turso | `X'…'` for a loaded file, an empty one too, whatever the column's type. Other values: into a column whose type says bytes (BLOB, BINARY), and into an untyped or NUMERIC one only in the grid's form for bytes (`0x` and uppercase hex pairs), so hex-looking text such as an Ethereum address stays text; never into a text column (TEXT affinity). In the `SET`, the INSERT and the key. |
| MySQL, MariaDB, Amazon Aurora MySQL, Cloud SQL para MySQL, TiDB, SingleStore, OceanBase (MySQL), Apache Doris, VeloDB, StarRocks, Databend | `X'…'`, in the `SET` and in the `WHERE`. |
| SQL Server, Azure SQL Database, Microsoft Fabric Data Warehouse, Babelfish for PostgreSQL | T-SQL's `0x…` (an empty file too, `0x`), into a `binary`, `varbinary` or `image` column, which a result types `BigBinary`, `BigVarBin` and `Image`, and a loaded file into any column (cast for a `sql_variant`); a binary key the same way. |
| Oracle, Oracle Autonomous Database | `TO_BLOB(HEXTORAW('…'))` into a BLOB and `HEXTORAW('…')` into a `RAW` (a result types a BLOB `LONG RAW`, as the client fetches it); past a SQL literal's 2,000 bytes, a PL/SQL block that builds a temporary LOB 16,000 bytes at a time, as the INSERT does. |
| PostgreSQL, AlloyDB para PostgreSQL, Amazon Aurora PostgreSQL, Cloud SQL para PostgreSQL, Apache Cloudberry, CockroachDB, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, Greengage DB, Greenplum, KingbaseES, Materialize, openGauss, RisingWave, TimescaleDB, YugabyteDB | `bytea`'s hex input, `'\x…'`, through each variant's own string literal (CockroachDB's `bytes` too). |
| Amazon Redshift | `FROM_HEX('…')` into a `VARBYTE`. |
| H2 (servidor PostgreSQL) | `X'…'` into its binary types. |
| Amazon Aurora DSQL | `'\x…'` into a `bytea`. |
| DuckDB | `from_hex('…')` into a BLOB. |
| SAP HANA | `X'…'` into a BLOB or VARBINARY (a binary key too). |
| IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS | `BX'…'` into a binary type, `X'…'` into text `FOR BIT DATA`. |
| Teradata | `'…'XB`. |
| Vertica | `X'…'`. |
| SAP ASE (Sybase), SAP SQL Anywhere | `0x…`. |
| Apache Hive, Cloudera CDP (Hive por HTTP) | `unhex('…')`. |
| Spark Thrift Server, Apache Kyuubi, Apache Ignite 2, Apache Ignite 3, Mimer SQL | `X'…'`. |
| Snowflake | `TO_BINARY('…', 'HEX')`. |
| Amazon Athena, Trino, Presto, Starburst | `X'…'` into a `varbinary` (where the connector takes UPDATE and INSERT: Iceberg tables, for instance); an empty file is `X''`. |
| Google BigQuery | `FROM_HEX('…')` into `BYTES`, in the `SET` and in the `WHERE`; a statement past the query limit (about 1 MB: a file of about 500 KB, written as hex) is refused before it's sent. |
| Dremio | `FROM_HEX('…')` into a `VARBINARY` (Iceberg tables), in the `SET` and in the `WHERE`. |
| Databricks SQL, Azure Databricks | `X'…'`. |
| Google Cloud Spanner | `FROM_HEX('…')`; a statement past its 1 MB limit (a file of about 500 KB, written as hex) is refused before it's sent. |
| Apache Phoenix | `DECODE('…', 'HEX')`. |
| TDengine | `'\x…'` into a VARBINARY (an empty file `'\x'`); a statement past its 1 MB limit is refused before it's sent. |
| LanceDB | `X'…'`. |
| Apache Cassandra, ScyllaDB, Amazon Keyspaces | A blob's `0x…`, through the typed update's `fromJson(…)`; on Apache Cassandra a statement past the native protocol's 16 MiB frame (a file of about 8 MiB) is refused before it's sent. |
| MongoDB, Amazon DocumentDB, FerretDB | `BinData(0, "…")`, in a field of a `find` whose values are all BinData (the column's type is `binData`), and a loaded file into any field. |
| Ahnlich, Ahnlich AI | An image or audio field's bytes. |

**A loaded file is marked as bytes.** The grid tells the change code which
values are files loaded as bytes (`RowChange::binary` for an edit, and per
new row for an INSERT), so where the column's type doesn't say it holds
bytes the driver doesn't guess from the text: SQLite and libSQL (an untyped
or NUMERIC column), SQL Server (a `sql_variant`, or a type not known),
Trino, Athena and TDengine (which otherwise take `0x` and hex for bytes,
and an empty `0x` for text) and MongoDB (a field whose values aren't all
BinData) write the loaded file as bytes, an empty one too. A new row's
cell in a column without a type on SQLite or libSQL, which has no value yet
to tell, offers both **Load text from file…** and **Load bytes from
file…**; on other engines an empty type name only means the type isn't
known, and a file goes as text there. A value typed in the cell keeps each
engine's rule above. The engines that decide by the
column's type alone need no mark. An older driver host ignores the mark.

Each driver has a unit test of the statement it writes. Checked live: the
engines of the table above that were, plus PostgreSQL, CockroachDB, H2,
Google BigQuery (the emulator) and Dremio; SAP HANA, Snowflake, Databricks,
Amazon Athena, Trino, Presto, Starburst and the ODBC presets have unit
tests only. The empty file was checked live on SQLite, libSQL, MongoDB and
FerretDB, and its literal on SQL Server, Trino and TDengine.

### Engines that don't load binaries yet

On these, **Load from file…** loads a text column but says, on a binary
one, that the engine doesn't write binaries yet: its change code would
write the `0x…` as text.

- **The results carry no column types:** Firebird, so the change code
  can't tell a binary column from a text one.
- **The engine behind it varies:** Arrow Flight SQL, Apache Calcite Avatica
  and ODBC (genérico).
- **No binary literal:** Amazon DynamoDB (PartiQL has none).
- **Untyped values:** Redis, Valkey, Dragonfly and etcd, whose values are
  bytes and text alike.
- **No binary type:** CrateDB, Manticore Search, Exasol, SQream DB and
  HeavyDB (OmniSciDB).
- **No UPDATE:** GreptimeDB (a row is replaced by inserting it again) and
  Apache Drill; Power BI and Oracle NetSuite (SuiteAnalytics Connect) are
  read-only.
- **Binary values that take no literal:** IBM Informix and GBase 8s
  (`BYTE` and `BLOB`), Archivos dBase (DBF) and Microsoft Access through
  their ODBC drivers.
- **Not checked against a server yet** (explicit pending items: each needs
  its binary literal verified before the driver says it writes bytes):
  KDB+, Denodo and Yellowbrick, and the ODBC presets Apache Impala, IBM
  Netezza, Actian Ingres, SAP MaxDB, CUBRID, NuoDB, Altibase, Dameng (DM),
  OpenLink Virtuoso, InterSystems IRIS, InterSystems Caché, Progress
  OpenEdge, Actian Zen (Pervasive PSQL), Ocient, Machbase and MonetDB.
- **Values are text or JSON:** ClickHouse, Timeplus Proton, Apache IoTDB,
  TimechoDB, ksqlDB, OrientDB, Couchbase, Azure Cosmos DB, Elasticsearch,
  OpenSearch, Open Distro for Elasticsearch, Apache Solr, CouchDB, Qdrant,
  Chroma, Pinecone, Milvus, Weaviate, Faiss, HelixDB, InfluxDB 1 (InfluxQL),
  InfluxDB 2 (Flux), InfluxDB 3 (SQL), Neo4j, Memgraph and Amazon Neptune:
  the grid shows no bytes to replace, and their change code writes every
  value as text or JSON.
- **Files are views:** Archivos CSV / Parquet / JSON (no edits).

## Named fields in structured values

A structured value (a row, struct, record, named tuple, composite or UDT)
shows each field under its name, as JSON, recursively in nested values,
arrays of them and maps whose values are them, directly in the grid and the
JSON tree view, without changing the SQL. `null`, an empty string `""` and
an empty array `[]` stay distinct, and integers beyond JavaScript's safe
range are shown as text.

| Engine | How |
|---|---|
| Trino, Starburst | The protocol sends a `row` as a positional array; DBine rebuilds it from the column's type (`row(customer_id bigint, "a b" varchar, …)`, quoted names included). |
| PrestoDB | Same, from the JSON text Presto sends for each structured value. |
| PostgreSQL and the engines on its protocol with composite types | A composite (`CREATE TYPE … AS (…)`, a table's row type) comes as positional text `(42,t,)`; DBine rebuilds it from the statement's description, where it has the field names. Needs the column types, so not on a connection set to the simple protocol, where it stays PostgreSQL's text. |
| ClickHouse | Named tuples come as objects (DBine asks for `output_format_json_named_tuples_as_objects`), in declared order. |
| Arrow Flight SQL | Arrow structs, lists and maps are shown as JSON (they were Arrow's display text, where `null` and `""` looked the same). |
| BigQuery, Spanner, Databricks, DuckDB, Snowflake (`OBJECT`), Cassandra and ScyllaDB (UDT), ksqlDB, Dremio, Drill, Couchbase, DynamoDB and the document engines | Already: the engine sends the field names. |

A row whose fields have no names keeps its positional array: Trino's
`row(integer, varchar)`, PostgreSQL's anonymous `ROW(1, 'x')` (its own text,
`(1,x)`), ClickHouse's `tuple(1, 'x')`, CQL tuples. Trino's own
`CAST(… AS JSON)` gives every unnamed field the key `""`, which repeats; an
unnamed field in a row that also has named ones is shown as `field<i>`
(0-based).

### Engines without it

- **Athena:** the API returns a `row` as Athena's text
  (`{customer_id=42, note=null}`) and the column type as just `row`, without
  its fields' types, so DBine shows that text: the names are there, but a
  `null` and the string `null` (or an empty string) can't be told apart.
- **Oracle object types:** the thin client DBine uses doesn't decode
  `DB_TYPE_OBJECT` values; `JSON_OBJECT(…)` in the query shows them as JSON.
- **Engines without structured types** (MySQL and MariaDB, SQL Server,
  SQLite and libSQL, Firebird, SAP HANA, Phoenix, Aurora DSQL, InfluxDB,
  IoTDB, TDengine, Redis, etcd, Power BI): nothing to show.

## AI assistant

It works with **all engines**. The prompt tells it each engine's query
language (SQL with its dialect, CQL, JSON/Mongo, Redis, Flux, Cypher or DAX) so
that it writes in the right syntax.

The database structure it receives as context comes from `database_schema`.
In an engine that does not implement it, the assistant answers without
structure and tells the user so; there are no other differences. Details in
`docs/ai-assistant.md`. In Power BI the structure also lists the model's measures (`measure 'T'[M]`), so the assistant writes `[Total Sales]` and not a rebuilt `SUM`, and a DAX hint tells it that DAX is not SQL and how it names tables, columns and measures, defines measures, limits rows and treats `BLANK`.

## Server-enforced reads (MCP and the AI assistant)

`run_query` and `explain` from MCP clients, the AI assistant's and the
scheduled tasks' agent step's reads, run without asking only where the server
enforces the read
(`Session::run_read_only`: one statement, in a read-only transaction rolled
back afterwards). Everywhere else the user approves each query first (the
MCP dialog, or the chat card for the assistant), unless the AI approval
setting is off (Settings › AI), and it then runs on the read-only session
with DBine's guard. The guard is defense in depth on both
paths, not the boundary.

| Engine | Reads enforced by the server | How |
|---|---|---|
| PostgreSQL, CockroachDB, Redshift, Greenplum, YugabyteDB, TimescaleDB, AlloyDB, Cloud SQL, Aurora PostgreSQL, Fujitsu Enterprise Postgres (and the other variants listed in `Variant::enforces_read_only`) | yes | `START TRANSACTION READ ONLY`, the statement through the extended protocol (one statement per Parse), `ROLLBACK`. Not with a connection set to the simple query protocol |
| MySQL 5.6.5+, MariaDB 10.0+ | yes | `START TRANSACTION READ ONLY`, one statement, `ROLLBACK` |
| SQLite | yes | One statement, on a connection that can't write, under an authorizer that only allows reading |
| libSQL / Turso | yes (servers with Hrana 3) | The server checks the statement is a read, between `BEGIN` and `ROLLBACK` on a stream of its own |
| EDB, KingbaseES, openGauss | no: approval | Autonomous transactions commit outside the read-only transaction |
| Denodo, RisingWave, Materialize, CrateDB, H2 | no: approval | No read-only transaction the server enforces |
| The other engines of the MySQL driver | no: approval | Not verified to enforce read-only transactions |
| Neo4j (5 and 2025) | yes | One Cypher statement in an auto-commit transaction in READ access mode (Bolt's `mode: "r"`), which the server enforces on a writable connection too ("Writing in read access mode not allowed"); DBine's read check runs first (procedures other than the index searches, `LOAD CSV`). Its function list is Neo4j's own, Cypher 25's vector functions included |
| Memgraph, Amazon Neptune | no: approval | No read access mode the server enforces |
| Power BI | yes (the API itself) | The query APIs only run DAX queries, which can't change a model, so there is no read-only transaction to open: the boundary is the service. A query that is one unit with one `EVALUATE` runs at once (through the driver's own splitter, at background priority, always with a timeout and a row limit); `DEFINE` plus several `EVALUATE`s, or anything else, asks for approval. The driver's `GRANT`, `REVOKE`, `RENAME` and `ALTER` commands are never read-only. Not tried against a tenant |
| Qdrant | no: approval | Whether a request only reads depends on the connection's API key (a read-only key is the user's choice), which DBine can't check, and the API has no read-only mode a request can ask for. The MCP and assistant reads ask for approval. |
| Chroma | no: approval | Chroma's own server checks no key, and on Chroma Cloud what a key may do depends on the key, which DBine can't check; the API has no read-only mode a request can ask for. The MCP and assistant reads ask for approval. |
| Pinecone | no: approval | Whether a request only reads depends on the permissions of the connection's API key, which DBine can't check, and the API has no read-only mode a request can ask for. The MCP and assistant reads ask for approval. |
| LanceDB | yes (DataFusion's planner) | DBine plans the read itself (`run_read_only`) with DDL, DML and statements disallowed, so a write can't run. A read that calls only DataFusion's built-ins and LanceDB's own `distance`, `exact_distance`, `cosine_distance`, `inner_product` and `fts` needs no approval: none has a side effect, and the context has no user functions. Any other function asks. |
| Faiss | no: approval | Every read asks, as a write does: the console is DBine's own reader of the index file, and nothing outside it enforces that a command only reads. |
| Milvus | no: approval | Whether a request only reads depends on the user's privileges or the API key, which DBine can't check, and the REST API has no read-only mode a request can ask for. The MCP and assistant reads ask for approval. |
| Ahnlich, Ahnlich AI | no: approval | Ahnlich has no read-only mode a command can ask for and no permissions per user, so the server can't enforce a read. The MCP and assistant reads ask for approval. (A connection marked read-only in DBine refuses every command that isn't on an allowlist of reads, checked on the parsed command; that is DBine's guard, not the server's.) |
| HelixDB | yes, for a native read batch (`POST /v2/query` with `request_type: "read"`); no for Cypher and SQL | The server refuses any mutation in a read batch, `create_index` included ("contains a persistent mutation"), and the driver rebuilds the batch before sending it, so what runs is what was checked; it runs without approval only as one batch with no query string in its path. A Cypher or SQL statement is classified read or write by its plan, but the server doesn't run it inside a read-only transaction, so it asks for approval. `GET`s, explains and anything else ask too. Checked live on v0.0.19. |
| Weaviate | yes (`SEARCH` and GraphQL queries) | A `SEARCH` (Weaviate's gRPC `SearchRequest` as JSON) goes only to gRPC's `Search` call, which has no way to write; it runs without approval when the text is exactly one `SEARCH` and every field it sets reads stored data (`collection`, `tenant`, `consistency_level`, `properties`, `metadata`, `group_by`, `limit`, `offset`, `autocut`, `after`, `sort_by`, `filters`, `bm25_search`, `near_vector`, `near_object` and the API flags; `hybrid_search`, `near_text` and the other `near_*` media, `generative`, `rerank` and `boost` ask), checked by the app on the text and by the driver on the message it sends, and pinned by a live test to the `SearchRequest` the server's version serves. Weaviate's GraphQL schema has no mutation or subscription type, so a query sent to `/v1/graphql` can't write whatever its text says (the live test checks the schema). The driver sends only a text that is exactly one GraphQL query, nothing around it. Some arguments and `_additional` fields call a model module (`nearText` and the other modules' `near…` searches, `ask`, `hybrid`, `generate`, `rerank`, `summary`…), which bills the user's AI provider, so DBine's check runs first: every argument, input key and `_additional` field must be one that reads stored data (`where`, `limit`, `offset`, `after`, `sort`, `nearVector`, `nearObject`, `bm25`, `groupBy`, `group`, `autocut`, `objectLimit`, `tenant`, `consistencyLevel`; `id`, `vector`, `vectors`, `distance`, `certainty`, `score`, `explainScore`, `creationTimeUnix`, `lastUpdateTimeUnix`, `isConsistent`, `group`), checked against Weaviate 1.41's schema. Anything else, `AGGREGATE` and every REST request ask for approval. Tested live on 1.41, with GraphQL and with it off |
| Every other engine | no: approval | Not implemented in its driver yet (`Unsupported`) |

A driver downloaded before this version doesn't know the call and answers
`Unsupported`: its reads ask for approval until it is updated.

Pending: for every engine in the last row that has a read-only mode the
server enforces, implementing `run_read_only` in its driver is an explicit
pending item; until then its reads are approved by the user.

## Notebook parameters

A notebook's `{{name}}` values ([notebooks.md](notebooks.md#parameters))
reach every engine, never as raw text. Where the driver binds
(`Session::execute_bound`) the value goes apart from the statement with the
driver's placeholders; everywhere else it is written as a literal by the
driver's quoting (`Driver::param_literal`, by default
`dbine_driver::params::literal` for the driver's language and dialect). A
driver that can't bind a statement says so before running anything, and the
app sends it with literals.

| Engine | How the value goes | Notes |
|---|---|---|
| SQL Server, Azure SQL, Fabric, Babelfish | Bound: `sp_executesql` with `@P1`, `@P2`… (NVARCHAR, BIGINT, DECIMAL, DATE, DATETIME2, BIT) | A batch that changes the session (`USE`, a session `SET`, a `#temp` table), `GO N` or several batches in one unit go with literals (`N'…'`): `sp_executesql` would undo the change when it ends |
| MySQL, MariaDB, Aurora MySQL, Cloud SQL for MySQL, TiDB, SingleStore, OceanBase | Bound: prepared statement with `?` | A unit with `DELIMITER` goes with literals |
| StarRocks, Doris, VeloDB, Databend, Manticore, GreptimeDB | Literals (`''` and `\\`) | Their prepared statements don't behave as MySQL's |
| Oracle | Bound: `:1`, `:2`… (VARCHAR2, NUMBER, DATE / TIMESTAMP, 1/0 for booleans) | DDL and SQL*Plus commands go with literals (Oracle binds no values in DDL) |
| SQLite | Bound: `?1`, `?2`… | |
| PostgreSQL and its variants | Literals: `E'…'` where `standard_conforming_strings` may be off, Redshift's backslash escapes, `DATE '…'` / `TIMESTAMP '…'` | The session reads results over the simple query protocol (text), which takes no bound values. Binding needs the extended protocol with binary results decoded per type: explicit pending item |
| ClickHouse | Literals with backslash escapes (the driver's own) | |
| DataFrame SQL cells (DuckDB) | Literals (standard strings) | A cell above that runs again on its connection gets its own engine's literals |
| MongoDB, FerretDB, DocumentDB | Literals: JSON strings, `ISODate("…")` for dates | |
| Redis, Valkey, Dragonfly | Literals: redis-cli quoting (`"…"` with `\xHH`) | NULL is refused: Redis has no null |
| InfluxDB (Flux) | Literals: Flux strings (`\${` escaped), RFC 3339 times | NULL is refused |
| Neo4j, Memgraph, Neptune | Literals: Cypher strings, `date('…')` / `localdatetime('…')` | Binding Cypher's `$name` parameters: explicit pending item |
| Power BI | Literals: DAX strings (`"…"`, a quote doubled), `TRUE()` / `FALSE()`, `BLANK()` for NULL, `DATE(y, m, d)` and `DATE(…) + TIME(…)` for dates | The query APIs take no parameters. A value that can't be a DAX literal is refused; `{{name}}` is never replaced inside a `'table name'`, a `[column]` or a string |
| Qdrant | Literals: each value is written as a JSON literal in the request | Qdrant takes no parameters apart from the JSON body |
| Chroma | Literals: each value is written as a JSON literal in the request | Chroma takes no parameters apart from the JSON body |
| Pinecone | Literals: each value is written as a JSON literal in the request | Pinecone takes no parameters apart from the JSON body |
| LanceDB | Literals: each value is written in the statement's text | The console takes no bound values |
| Faiss | Literals in the command's JSON body | The console takes no bound values: each value goes in the body of the command |
| Milvus | Literals: each value is written as a JSON literal in the request | Milvus takes no parameters apart from the JSON body |
| Ahnlich, Ahnlich AI | Literals: each value is written into the command, as Ahnlich's language takes it | Ahnlich takes no parameters apart from the command |
| HelixDB | One Cypher or SQL statement takes bound values; a native query or an HTTP request takes none apart from its JSON: each value is written as a literal | HelixDB 2 only; a server without Cypher and SQL (before image v0.0.13) takes no parameters |
| Weaviate | Literals: each value is written as a literal in the GraphQL or in the search's or the request's JSON | Weaviate takes no parameters apart from the query |
| Every other engine | Literals of its language and dialect | Binding in the drivers whose client takes bound values (Snowflake, BigQuery, Trino, Cassandra, Spanner, DuckDB…): explicit pending item |

A driver downloaded before this version doesn't know `ExecuteBound` or
`ParamLiteral`: the first answers `Unsupported` (literals), the second falls
back to the contract's literal for the driver's dialect.

**Tested against real servers** (`params_live_tests.rs`): PostgreSQL,
SQL Server, MySQL, Oracle, SQLite, MongoDB and Redis, each with a value made
to break out of its literal (`'; DROP TABLE …; --`), which stays data.

## On connect

A connection's "On connect" statements ([connections.md](connections.md#on-connect))
run in every new session of the connection, before anything else. Every
engine that keeps a session between statements has them; the "Add…" menu
offers that engine's templates. Values of `${NAME}` variables are written as
the engine's string literals (`Driver::param_literal`, the same quoting as
[notebook parameters](#notebook-parameters)).

| Engine | Templates in "Add…" | Lands the session (runs only in sessions opened without a database) |
|---|---|---|
| DuckDB, DuckDB files | Remote DuckDB server (Quack: `INSTALL`/`LOAD quack`, `ATTACH 'quack:host:port' AS alias (TOKEN ${VAR})`, `USE alias`), attach PostgreSQL / MySQL (a temporary `SECRET` with the password's variable), attach SQLite, load an extension, S3 credentials (`CREATE OR REPLACE SECRET`) | `USE alias` |
| PostgreSQL and its family (CockroachDB, YugabyteDB, Aurora, Redshift, Aurora DSQL…) | `search_path`, `statement_timeout`, `SET ROLE`, time zone | — (`\c` isn't a statement) |
| MySQL, MariaDB and their family (TiDB, SingleStore, OceanBase, StarRocks…) | `sql_mode`, `time_zone`, `USE` | `USE db` |
| SQL Server, Azure SQL, Fabric, Babelfish, Sybase ASE | `USE`; on SQL Server also `LOCK_TIMEOUT`, `DATEFORMAT`, `LANGUAGE` | `USE db` |
| Oracle, Dameng | `CURRENT_SCHEMA`, `NLS_DATE_FORMAT`, `TIME_ZONE` (`ALTER SESSION`) | — |
| SQLite, libSQL | `PRAGMA foreign_keys = ON`; SQLite also `ATTACH DATABASE` | — |
| Snowflake | `USE ROLE` / `WAREHOUSE` / `DATABASE` / `SCHEMA`, `QUERY_TAG`, `TIMEZONE` | `USE DATABASE` (`USE ROLE`, `WAREHOUSE`, `SCHEMA` don't land it) |
| ClickHouse | `USE`, `max_execution_time` | `USE db` |
| Trino, Presto, Starburst | `USE catalog.schema`, `SET SESSION` | `USE` |
| Databricks | `USE CATALOG`, `USE SCHEMA` | — |
| BigQuery | `@@dataset_id`, `@@query_label` | — |
| Hive, Impala, Cloudera, Spark SQL, Kyuubi (ODBC presets) | `USE`, `SET name=value` | `USE db` |
| Db2, SAP HANA | `SET SCHEMA` | — |
| Vertica | `SET SEARCH_PATH` | — |
| Exasol | `OPEN SCHEMA` | — |
| Teradata | `DATABASE` | — |
| Informix, GBase 8s | `SET LOCK MODE TO WAIT` | — |
| Apache Drill | `USE` | `USE` |
| ksqlDB | `SET 'auto.offset.reset'` | — |
| Redis, Valkey, Dragonfly | `SELECT n`, `CLIENT SETNAME` | `SELECT n` |
| MongoDB, FerretDB, DocumentDB | `use db` | `use db` |
| Cassandra, ScyllaDB, Keyspaces | `USE keyspace` | `USE keyspace` |
| Neo4j, Memgraph | `:use db`, `:param name => ${VAR}` | `:use db` |
| Neptune | `:param` | — |
| Every other engine with sessions (Firebird, H2, Phoenix, the other ODBC presets…) | None: the statements are typed | `USE` where the engine has it |

A statement that lands the session (`USE db`, Redis `SELECT n`, Mongo
`use db`, Cypher `:use db`) runs only in sessions opened without a
database. The explorer expands where the connect session landed, and a
session DBine opens for one database stays there. On DuckDB a database that
only exists once the setup attaches it (the Quack remote) opens in a new
instance by running the whole setup first.

**Read-only connections.** On SQL engines only session statements run:
`SET`/`RESET` of the session (not `GLOBAL`/`PERSIST`, not the transaction or
read-only mode, not `session_replication_role`), `USE`, `ALTER SESSION`,
DuckDB's `ATTACH … (READ_ONLY)`, `INSTALL`/`LOAD` of an extension and its
temporary `CREATE SECRET`, SQLite's connection `PRAGMA`s
(`foreign_keys`, `busy_timeout`, `cache_size`… not `journal_mode` or
`user_version`) and `ATTACH` (opened read-only like the main file), Exasol's
`OPEN SCHEMA` and Teradata's `DATABASE`. Anything else, or any of those with
a word that writes in it, refuses the connection and names the statement.
The session is then wrapped by the read-only guard, as always. Non-SQL
drivers refuse writes themselves on read-only connections.

**Errors.** A failed statement's message leads with its cause and the
statement's number and kind (`(sentencia 3, ATTACH)`). Causes read from
the engine's message: "could not connect", "connection refused", "timed
out" (the server doesn't answer, by the address in the message), "could not
resolve" (not found), "authentication failed", "invalid token", "login
failed" (credentials refused), and DuckDB's "failed to download extension"
/ "failed to install" (an extension that couldn't be downloaded: set the
connection's extension repository). Any other is the engine's first line
without DuckDB's `… Error:` prefixes, cut at 140 characters; the whole
message follows on the next line.

**DuckDB's extension repository.** The DuckDB and data-file connections
have an "Extension repository" option (Advanced tab, option
`extension_repository`): an `http(s)://` address or an absolute folder
(`/…`, `C:\…`, `\\server\…`), validated and written as an escaped literal.
Every session runs `SET custom_extension_repository = '…'; SET
autoinstall_extension_repository = '…'` first, before the On connect
statements. DBine's own local DuckDB (the encrypted results store's
`httpfs`, DataFrame SQL's `spatial` and `excel`, the Python notebook's
`duckdb`) doesn't read it: those installs still go to DuckDB's repository.

**Quack and read-only.** The templates add `READ_ONLY` to the `ATTACH` on a
read-only connection, and DuckDB reports the remote catalog as read-only
(`duckdb_databases().readonly`). Tested with DuckDB 2.0.0 and the `quack`
extension: the Quack server does **not** enforce the client's `READ_ONLY`.
An `INSERT` or `CREATE TABLE` sent on that attachment by a plain DuckDB
client changed the server's data. In DBine the read-only guard refuses
those statements before they reach DuckDB, so the protection on a
read-only DBine connection is DBine's guard, not the server. A server that
must not be written should be served by a login that can't write.

**A dropped connection.** Some drivers put a new connection in place of a
broken one by themselves: SQL Server (the server ended the session, a
severity 20 error, a connection out of step), MySQL (a protected read that
couldn't be undone), Oracle (a session the interrupter killed) and
Memgraph (a statement abandoned mid-stream; its `USE DATABASE` lives on the
server). On a session with a setup they don't: the call fails as a lost
connection, DBine drops the session, and the next run, explorer read or
MCP call opens a new one that runs the setup again. Nothing runs on a bare
connection without it. Neo4j keeps its `:use` and `:param` on DBine's
side, so its reconnect keeps them. Tested on SQL Server by killing the
session (`KILL <spid>`) from another connection.

### Engines without it

| Engine | Why |
|---|---|
| Athena, Dremio, DynamoDB, Cosmos DB, Couchbase, CouchDB, Elasticsearch, OpenSearch, Open Distro, Solr, InfluxDB (1, 2 and 3), IoTDB, TimechoDB, TDengine, HelixDB, OrientDB, Power BI | Each request stands alone over HTTP: there's no session for a statement to set |
| Chroma, Milvus, Pinecone, Qdrant, Weaviate, Faiss, LanceDB, Ahnlich, Ahnlich AI | Vector engines without session statements: each request carries everything it needs |
| etcd | Key-value API without a session state to set |
| Spanner | Sessions are pooled by the client library; there are no session statements |
| Arrow Flight SQL | The server keeps no session state the protocol can set |
| kdb+ | A q process's state is shared by every client: a statement would change it for all of them, not for one session |

A managed (DBine Enterprise) connection doesn't run a local setup: the
company's console defines its sessions.

**Tested against real servers** (`on_connect/live_tests.rs`): PostgreSQL,
MySQL, SQL Server and Oracle (a value made to break out of its literal stays
text, a failing statement is named without its value, a write in a
read-only setup is refused), and DuckDB in memory attached to a Quack
server the test starts in a second process (it lands on the remote, the
explorer lists the remote's tables, a session opened for the remote runs
the setup first, a wrong token is named as statement 3, read-only attaches
`READ_ONLY` and refuses writes).

## Format code

The **Format** button of the query (⇧⌥F) formats the selection, or everything
if nothing is selected, in a single step that ⌘Z undoes. The formatters are
loaded the first time they are used (`web/src/composables/formatCode.ts`).

| Language | Engines | How |
|---|---|---|
| SQL | all SQL engines | `sql-formatter` with the engine's dialect: T-SQL (SQL Server, Sybase; `GO` batches are formatted one by one), PostgreSQL, MySQL, MariaDB, SQLite, PL/SQL (Oracle), Db2, Hive, Spark (Databricks), Trino, Snowflake, BigQuery, Redshift, N1QL (Couchbase), DuckDB, TiDB, SingleStore, ClickHouse; generic SQL for the rest. The library's `{{parameters}}` stay whole on every dialect |
| CQL | Cassandra, ScyllaDB, Keyspaces | generic `sql-formatter` |
| JSON / MongoDB | MongoDB and compatibles, Elasticsearch, Cosmos DB and engines with JSON queries | indented JSON if it is JSON; otherwise `js-beautify` (the MongoDB shell is JavaScript) |

The formatter **profiles** (Settings › Format: case, indentation, line breaks,
widths) apply to the SQL and CQL rows, on every engine in them. The JSON /
MongoDB formatter has no options: it keeps its 2-space indentation.

**Format** on a project's folder or files (`docs/projects.md`) formats only
the SQL and CQL scripts (`.sql`, `.psql`, `.ksql`, `.n1ql`, `.cql`), with the
same dialects and profiles; the other languages' files are left alone.

**No formatter** (the button is disabled and explains why):

- Redis and its compatibles, etcd and Ahnlich: their consoles take one
  command per line, so there is nothing to format.
- Flux (InfluxDB 2), Cypher (Neo4j, Memgraph, Neptune), KDB+'s q and
  Weaviate's GraphQL: there is no formatter for them that runs inside the app.
- DAX (Power BI): there is no reliable formatter for the browser, and the
  online DAX ones would receive the code.

## Run step by step

**Run step by step** ([query-editor.md](query-editor.md#run-step-by-step))
goes through the units a whole run goes through (`split_script`, the driver's
own split) and sends each one on the tab's session as a single unit
(`execute_query` with `mode: unit`, never cut again). It works on every engine
whose editor runs a script statement by statement or splits it itself: every
SQL engine (the ODBC presets included; Teradata keeps a macro or a
`REPLACE PROCEDURE` body as one statement, as its `execute` does), Power BI
(each `DEFINE` / `EVALUATE` query), InfluxDB 1 and 3, and the consoles and
shells that cut their own scripts: MongoDB and its compatibles, Redis and its
compatibles, etcd, Cassandra / ScyllaDB / Keyspaces (CQL and cqlsh commands),
Neo4j / Memgraph / Neptune (Cypher and `:commands`), KDB+, CouchDB, Cosmos DB,
DynamoDB, Elasticsearch / OpenSearch / Solr, and the vector engines' consoles
(Qdrant, Chroma, Pinecone, Weaviate, Milvus, Faiss, Ahnlich, HelixDB).

**Engines without it** (the action is hidden):

| Engine | Reason |
|---|---|
| Snowflake | The SQL API gives every request a server session of its own, so a statement per request would lose the temp tables, variables and transaction of the ones before it. A script runs as one request. |
| BigQuery | A script is one job of BigQuery scripting: its variables and `BEGIN … END` blocks span its statements and don't exist outside that job. |
| InfluxDB 2 (Flux) | A Flux query is one pipeline with no statements: there is nothing to step through. |

## Command line (`dbine`)

The `dbine` command line ([`cli.md`](cli.md)) addresses the saved connections
of every engine, by name or id, with the passwords saved in DBine.

| What | Where it works |
|---|---|
| DBine Enterprise connections | not available: their sign-in needs the app window |
| `compare` and `snapshot` | the engines with schema compare ([Compare schemas](#compare-schemas)); `--script` writes in the target's engine, also for a snapshot's or a folder's |
| `run --atomic` | the engines with manual transactions: Actian Ingres, Actian Zen (Pervasive PSQL), AlloyDB para PostgreSQL, Altibase, Amazon Aurora DSQL, Amazon Aurora MySQL, Amazon Aurora PostgreSQL, Amazon Redshift, Apache Calcite Avatica, Apache Cloudberry, Apache Ignite 2, Apache Ignite 3, Apache Phoenix, Archivos CSV / Parquet / JSON, Arrow Flight SQL, Azure SQL Database, Babelfish for PostgreSQL, CUBRID, Cloud SQL para MySQL, Cloud SQL para PostgreSQL, CockroachDB, Couchbase, Dameng (DM), DuckDB, EDB Postgres Advanced Server, Exasol, Firebird, Fujitsu Enterprise Postgres, GBase 8s, Google Cloud Spanner, Greengage DB, Greenplum, H2 (servidor PostgreSQL), IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS, IBM Informix, IBM Netezza, InterSystems Caché, InterSystems IRIS, KingbaseES, MariaDB, Memgraph, Microsoft Access, Microsoft Fabric Data Warehouse, Mimer SQL, MonetDB, MySQL, Neo4j, NuoDB, ODBC (genérico), OceanBase (MySQL), OpenLink Virtuoso, Oracle, Oracle Autonomous Database, PostgreSQL, Presto, Progress OpenEdge, SAP ASE (Sybase), SAP HANA, SAP MaxDB, SAP SQL Anywhere, SQL Server, SQLite, Starburst, Teradata, TiDB, TimescaleDB, Trino, Vertica, Yellowbrick, YugabyteDB, libSQL / Turso, openGauss |
| `run --atomic`: structure statements rolled back | a CREATE, ALTER or DROP is undone with the rest only on these; on the other engines above each one commits by itself, so what ran before it stays, and the command warns: AlloyDB para PostgreSQL, Amazon Aurora PostgreSQL, Apache Cloudberry, Azure SQL Database, Babelfish for PostgreSQL, Cloud SQL para PostgreSQL, DuckDB, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, Greengage DB, Greenplum, IBM Db2 (LUW), KingbaseES, PostgreSQL, SQL Server, SQLite, TimescaleDB, libSQL / Turso, openGauss |
| Production classification (`run`) | point 6's: on engines without a statement classifier, only the known reads run without `--yes-production` |

## Profiler

Right click on a database › **Profiler** opens a tab with every query that
any client runs against that database, live, like SQL Server's Profiler:
time, duration, text, database, user, client (host or address), application,
rows and error. The application comes from what the engine reports (SQL
Server's program name, PostgreSQL's `application_name`, MongoDB's `appName`,
MySQL's `program_name`…); where it does not report it, it stays empty.

In the tab, the row under the headers filters what is captured: while a
filter is set, only the queries that pass are kept. Duration and rows accept
`> 500`, `< 1s`; text, `contains`, `!doesn't contain`, `=equals`; user, client
and application are chosen from the values seen. Right click on a row filters
by its user, client, application or database, or with **Filter the ones like this query**: the
same text with other values (without literals, numbers or comments). With
that filter it shows how many times it ran and its average, minimum, p95 and
maximum duration. The contract is in `crates/dbine-driver/src/profiler.rs`
and each driver implements it in its `src/profiler.rs`.

There are two modes:

- **Full:** the engine records every query (Extended Events, MongoDB's
  profiler, a history or a query log) and DBine reads what is new every
  second.
- **Sampling:** the engine only shows what is running, or each connection's
  last query. DBine looks every 100 ms and reports each query once, when it
  finishes. Queries shorter than that interval may not appear; the tab says
  so.

**Changes on the server.** If an engine needs something turned on to
capture, DBine turns it on at start, the tab shows it in yellow, and restores
it on stop, on closing the tab or on closing the app. On read-only
connections it changes nothing: it uses what is already available or
explains why it cannot. There is only one active profiler per connection, so
that the one that stops first does not restore what the other still uses. If
the app closes abruptly, the next start cleans up the Extended Events
session that was left; in the other engines the setting stays on (the next
profiler finds it that way and does not touch it) and has to be reverted by
hand.

**Start.** A tab opened from the menu starts by itself. A tab restored when
the app reopens waits for "Start", because starting can change the server's
configuration.

### By engine

| Engine | Mode | Source | What it turns on (and restores) |
|---|---|---|---|
| SQL Server, Managed Instance | full | Extended Events (batches, RPC and errors), filtered by database | An Extended Events session; needs ALTER ANY EVENT SESSION. Without that permission or in read-only: sampling of `sys.dm_exec_requests` |
| Azure SQL Database | full | Extended Events at database level | Same as SQL Server |
| Fabric Warehouse | sampling | `sys.dm_exec_requests` | — (it has no Extended Events) |
| Babelfish | sampling | `pg_stat_activity` + `sys.dm_exec_sessions` | — |
| PostgreSQL and compatibles (Aurora, AlloyDB, Cloud SQL, EDB, Fujitsu, KingbaseES, openGauss, TimescaleDB, YugabyteDB, Greenplum, Cloudberry, Greengage) | sampling | `pg_stat_activity` | — (without superuser or `pg_read_all_stats`, only your own queries) |
| CockroachDB | sampling | `crdb_internal.cluster_queries` (the whole cluster) | — |
| Redshift | full | `sys_query_history` | — |
| Yellowbrick | full | `sys.log_query` | — |
| CrateDB | full | `sys.jobs_log` | — |
| Materialize | full | `mz_internal.mz_recent_activity_log` | Raises the statement logging sample rate to 1; only the `mz_system` role can. Otherwise it explains why it does not capture |
| H2 | sampling | `INFORMATION_SCHEMA.SESSIONS` | — |
| MySQL, Aurora MySQL, Cloud SQL | full | `performance_schema.events_statements_history_long` | The Performance Schema consumers that were off. In read-only: the last 10 queries per connection |
| MariaDB | sampling | `information_schema.PROCESSLIST` | — (Performance Schema is only enabled by restarting) |
| TiDB | full | `CLUSTER_SLOW_QUERY` | `tidb_slow_log_threshold` at 0. In read-only: sampling of `CLUSTER_PROCESSLIST` |
| OceanBase | full | `GV$OB_SQL_AUDIT` | — |
| StarRocks, Doris, VeloDB | sampling | `SHOW FULL PROCESSLIST` (only the connected frontend) | — |
| SingleStore | sampling | PROCESSLIST | — |
| Databend | sampling | `system.processes` | — |
| Manticore | sampling | `SHOW THREADS` (searches longer than ~100 ms) | — |
| GreptimeDB | sampling | `information_schema.process_list` | — |
| Oracle, Autonomous Database | sampling | `V$SESSION` + `V$SQL` + `V$SQLSTATS` | — (needs SELECT_CATALOG_ROLE; ASH/AWR are not used because of their license) |
| Firebird | sampling | `MON$STATEMENTS` | — |
| SAP HANA | full | `M_EXPENSIVE_STATEMENTS` | The expensive statements trace (`global.ini`), with a 1 µs threshold. If it cannot: sampling of `M_ACTIVE_STATEMENTS` |
| ClickHouse, Timeplus Proton | full | `system.query_log` | — (it asks for `SYSTEM FLUSH LOGS`; without that permission queries arrive with up to ~7.5 s of delay) |
| Trino, Presto, Starburst | full | the coordinator's query list (`/v1/query`, ~100 recent) | — |
| TDengine | sampling | `performance_schema.perf_queries` (the whole server; only queries longer than ~1 s) | — |
| MongoDB | full | `system.profile` | Profiling level 2 and `sampleRate` 1. In read-only it reads what is already recorded, or samples `currentOp` if it is off |
| MongoDB Atlas (shared tier), Cosmos DB, mongos, DocumentDB | sampling | `currentOp` | — |
| Redis, Valkey, Dragonfly | full | `MONITOR` (no durations; it has a cost on heavily loaded servers) | — |
| Cassandra 4.0+ | sampling | `system_views.queries` of each node (all keyspaces) | — |
| ScyllaDB | full | `audit.audit_log` | The audit categories and keyspace; requires Scylla started with `audit: table` |
| Couchbase | full | `system:completed_requests` | `queryCompletedThreshold` at 0 |
| Elasticsearch, OpenSearch, Open Distro | sampling | `_tasks` of running searches | — |
| Qdrant | sampling | `GET /profiler/slow_requests`: Qdrant's log of requests of 50 ms or more (the slowest of each group of equal requests and how many there were; the 32 slowest groups of each kind of request since the server started). Faster requests don't appear | — (needs a manage key or a JWT with access `m`) |
| Milvus | sampling | The slow-query log of the management port (`/api/v1/_cluster/slow_query`): every query and search of any client that took longer than `proxy.slowQuerySpanInSeconds` (1 s by default), each with its trace id. Faster ones don't appear | — (needs the management port; Zilliz Cloud doesn't expose it) |
| Neo4j | sampling | `SHOW TRANSACTIONS` | — |
| Memgraph | sampling | `SHOW TRANSACTIONS` (the whole server) | — |
| Neptune | sampling | openCypher, Gremlin and SPARQL status pages | — |
| InfluxDB 1.x | sampling | `SHOW QUERIES` | — |
| InfluxDB 3 | full | `system.queries` (the whole server) | — |
| IoTDB, TimechoDB | sampling | `SHOW QUERIES` | — |
| Dremio | full | `sys.jobs_recent` | — |
| Apache Drill | full | REST API profiles | — |
| Snowflake | full | `INFORMATION_SCHEMA.QUERY_HISTORY` (every 3 s; keeps the warehouse on) | — |
| BigQuery | full | `jobs.list` API (needs `bigquery.jobs.listAll` to see everyone's) | — |
| Athena | full | the workgroup's `ListQueryExecutions` (no user) | — |
| Databricks | full | Query History API (the whole workspace) | — |
| Cloud Spanner | sampling | `SPANNER_SYS.OLDEST_ACTIVE_QUERIES` | — |

### CPU, reads and writes

When the engine reports them, the tab adds the **CPU**, **Reads** and
**Writes** columns. They appear only if the engine reports that figure, and
the unit is in the header's tooltip (each engine counts differently: pages,
rows, bytes, documents). With the "same queries" filter on, the summary shows average,
minimum, p95 and maximum of each figure, in addition to the duration.

| Engine | CPU | Reads | Writes |
|---|---|---|---|
| SQL Server (Extended Events) | yes | `logical_reads` (pages) | pages |
| SQL Server (sampling, DMVs) | yes, while it runs | yes, while it runs | yes, while it runs |
| MySQL 8.0.28+ | yes: turns on the `events_statements_cpu` consumer while profiling and turns it off on stop; in read-only no CPU is shown | rows examined | no |
| MariaDB | no | rows examined | no |
| TiDB | no | keys (`Process_keys`) | keys (`Write_keys`) |
| Databend | no | bytes read | bytes written |
| Oracle | yes | `BUFFER_GETS` (blocks) | `DIRECT_WRITES`: direct writes only (normal DML is written by DBWR later) |
| SAP HANA | yes | no | no |
| Firebird | no | page fetches (pages) | page marks (pages) |
| ClickHouse, Timeplus Proton | yes | rows read | rows written |
| Snowflake | no | bytes scanned | bytes written |
| BigQuery | "CPU" is slot time (can exceed the duration) | bytes processed | no |
| Databricks | "CPU" is total task time | bytes read | bytes written |
| Athena | no | bytes scanned | no |
| Trino | yes | rows processed | bytes written |
| Presto | yes | rows | no |
| Dremio | yes | rows scanned | no |
| InfluxDB 3 | compute time | no | no |
| MongoDB | yes (Linux servers only, 6.3+) | documents examined | documents written |
| MongoDB in sampling (`currentOp`) | no | no | no |
| Couchbase | yes | documents read | documents written |
| OpenSearch | yes | no | no |
| Neo4j | if `db.track_query_cpu_time` is on | pages | no |

**No figures**, and why:

| Engine | Reason |
|---|---|
| PostgreSQL and compatibles | `pg_stat_activity` has no per-statement figures; `pg_stat_statements` aggregates by query shape, not by execution |
| Babelfish | It samples `pg_stat_activity`: same case as PostgreSQL |
| Cloud Spanner | `OLDEST_ACTIVE_QUERIES` does not have them; `QUERY_STATS` is per minute and per query shape |
| Apache Drill | They would be in each query's full profile: an extra request per statement is needed |
| TDengine | `performance_schema.perf_queries` only has the elapsed time, the number of subqueries and connection data |
| IoTDB | `SHOW QUERIES` only returns the id, the DataNode, the elapsed time and the statement |
| InfluxDB 1.x | `SHOW QUERIES` only gives the duration and the state |
| Elasticsearch | The tasks API has no CPU or I/O (OpenSearch does report CPU) |
| Cassandra | `system_views.queries` only has the queued time and the running time |
| ScyllaDB | The audit log has no costs, not even the duration |
| Memgraph, Neptune | `SHOW TRANSACTIONS` and the status APIs have no CPU or I/O |
| Redis, Valkey, Dragonfly | `MONITOR` only gives the command |

### Engines without profiling

| Engine | Reason |
|---|---|
| SQLite, DuckDB, local libSQL | They are embedded databases: queries from other processes do not go through any server that shows them |
| LanceDB | It is embedded (and a service in LanceDB Cloud and Enterprise): there is no server that records other clients' queries. The plan of your own query is in **Explain** |
| Faiss | It is a library, not a server: there are no other clients' queries to record |
| Remote libSQL (Turso) | Its protocol does not expose other clients' queries |
| Chroma | It keeps no log of requests or of slow ones, and its API has no running requests to list |
| Aurora DSQL | It has no `pg_stat_activity` or query history |
| Pinecone | It keeps no record of the requests it receives that its API can read: how many searches and writes it served, and how long they took, are in the project's Prometheus metrics |
| InfluxDB 2 (Flux) | It does not implement `SHOW QUERIES` and the query log only goes to the server's files |
| FerretDB | It has no `profile` command and its `currentOp` does not show the query, the client or the user |
| Amazon Keyspaces | Other clients' queries are only left in CloudTrail |
| DynamoDB, Cosmos DB (NoSQL) | Only in CloudTrail or Azure Monitor, outside the protocol |
| CouchDB, etcd, OrientDB, Phoenix, Solr, ksqlDB, Flight SQL | Their protocol has no way to see other clients' queries |
| HelixDB | It keeps no log of the queries it runs. `GET /v2/diagnostics` shows the recent queries that miss an index or read without a limit, and DBine shows them in the server's health check |
| Weaviate | It keeps no log of the queries it serves: its API doesn't show other clients' queries. Its times by kind of query are in the Monitor, with the metrics port |
| Power BI | The REST APIs have no trace: other clients' queries are visible only through XMLA traces (Premium, Premium Per User and Fabric; out of scope) or Fabric workspace monitoring and Log Analytics, which store them in Kusto |
| Ahnlich, Ahnlich AI | Its protocol has no call to see other clients' commands. Started with `--enable-tracing` and `--otel-endpoint`, the server sends its own traces to an OpenTelemetry collector, outside DBine. |
| Cassandra 3.x | `system_views` exists since 4.0 |
| ODBC presets | Depends on the engine behind each preset: pending, preset by preset |

### Tested against real servers

With two sessions: one captures and the other runs a slow and a fast query.
The test verifies that each one appears only once, the slow one with its
duration, and that the profiler's own queries do not leak in. When the driver
turns something on in the server, it also verifies that it ends up restored.

- **Passed:** PostgreSQL 16, CockroachDB, YugabyteDB, CrateDB, H2, SQL Server
  (Extended Events and read-only sampling), Babelfish, Oracle, Firebird,
  MySQL 8.4 (and read-only), MariaDB 11, TiDB, StarRocks, Manticore,
  GreptimeDB, ClickHouse, Proton, Trino, Presto, TDengine, MongoDB 7 (and
  `currentOp` sampling), Redis 7, Valkey, Dragonfly, Cassandra 5,
  ScyllaDB, Couchbase 8, Elasticsearch 8, OpenSearch 2, Open Distro, Qdrant 1.20, Milvus 2.6, Neo4j 5
  (Community and Enterprise), Memgraph, InfluxDB 1.8 and 3, IoTDB 1.3 and 2.0,
  Dremio 26, Drill 1.22 and the BigQuery emulator.
- **Materialize:** the container does not allow turning on statement logging
  (`mz_system` is needed); it was tested that it explains this.
- **Untested** (no container or no account): Azure SQL, Fabric, HANA,
  Redshift, Yellowbrick, OceanBase, SingleStore, Doris, VeloDB, Databend,
  Starburst, DocumentDB, Neptune, TimechoDB, Snowflake, Athena, Databricks and
  Cloud Spanner (its emulator has no `SPANNER_SYS`).

## Compare schemas

Compare works in all engines that read their structure
(`database_schema`). Applying the changes, that is "Sync"
(`Driver::sync_script`), depends on what each engine lets you change with
DDL. What an engine cannot do is left as a warning in the script, not as a
statement that fails. How to use it: `docs/schema-compare.md`.

### What is compared in each engine

Besides columns, keys and indexes by columns, each engine compares the
following.

**PostgreSQL and compatibles.** Indexes with `INCLUDE`/`STORING`, any method
(`gin`, `gist`, `brin`, `hash`, `spgist`, `bitmap`, `ubtree`, `hnsw`…),
options (storage parameters, `NULLS NOT DISTINCT`, `DESC`, `NULLS`, operator
class, `COLLATE`), expression indexes (including full-text ones with
`tsvector`) and `EXCLUDE` as an index type. `CHECK`. Sequences (not identity
or `serial`), enum, domain, composite and range types, synonyms in openGauss,
EDB and KingbaseES. Materialize: list, map and record types. H2: sequences
and domains. Yugabyte: `HASH`, `DESC`, `ybgin`. RisingWave: `DESC`,
`INCLUDE`, `DISTRIBUTED BY`. CrateDB: full-text indexes (with analyzer and
`INDEX OFF`) and `CHECK`. DSQL: `CHECK` (`NOT VALID` and `ASYNC VALIDATE` are
added), `WHERE`, `NULLS NOT DISTINCT`, domains and sequences.

**SQL Server.** All index types (clustered, nonclustered, unique, filtered,
columnstore, XML, spatial, hash), `INCLUDE`, options (`FILLFACTOR`,
`PAD_INDEX`, `IGNORE_DUP_KEY`, `STATISTICS_NORECOMPUTE`, row and page locks,
`OPTIMIZE_FOR_SEQUENTIAL_KEY`, `DATA_COMPRESSION`, `COMPRESSION_DELAY`,
`BUCKET_COUNT`, spatial), full-text indexes (`KEY INDEX`, catalog, change
tracking, stoplist, search property list, language, type column and
statistical semantics per column), `CHECK`, `UNIQUE` constraint versus index,
sequences, synonyms, alias and table types, full-text catalogs and stoplists
(modified in place). Babelfish: types only. Fabric: none.

**MySQL and compatibles.**
- MySQL, Aurora, Cloud SQL: `CHECK` (including `NOT ENFORCED`), prefixes,
  `DESC`, functional indexes, `INVISIBLE`, `COMMENT`, `FULLTEXT WITH PARSER`,
  `SPATIAL`, `USING HASH/BTREE`, spatial SRID.
- MariaDB: table and column `CHECK` (the latter as part of the column's
  type), `DESC`, `IGNORED`, `COMMENT`, `FULLTEXT`, `SPATIAL`, `HASH` unique,
  sequences.
- TiDB: clustered primary key as a table option, prefixes, expression
  indexes, `INVISIBLE`, `COMMENT`, sequences, `CHECK` (needs
  `tidb_enable_check_constraint`).
- StarRocks, Doris, VeloDB: indexes from `SHOW INDEX` (`BITMAP`, `NGRAMBF`,
  `GIN`/inverted), `bloom_filter_columns` and rollups (`ROLLUP` type).
- GreptimeDB: `INVERTED`, `FULLTEXT` and `SKIPPING` indexes, and the `ttl`,
  `append_mode` and `compaction` options.
- Manticore: table settings (`morphology`, `min_infix_len`…).
- SingleStore: `SHARD KEY`, `SORT KEY` and table type, as table options.
- OceanBase and Databend: sequences. Databend also inverted, ngram and
  aggregating indexes.

**Oracle (and Autonomous).** `CHECK` (not the `NOT NULL` ones), normal,
bitmap, function and domain indexes (Oracle Text as `FULLTEXT`, Spatial as
`SPATIAL`, the rest as `DOMAIN` with `INDEXTYPE` and `PARAMETERS`), `REVERSE`,
`COMPRESS`, `INVISIBLE`, `LOCAL`/`GLOBAL` partitioning, sequences (the
initial value is `LAST_NUMBER`, so a used sequence differs), synonyms (public
ones under `PUBLIC`) and object, `TABLE OF` and `VARRAY` types.

**SAP HANA.** `CHECK`, `FULLTEXT` indexes with all their settings, `CPBTREE`
and `INVERTED`, sequences, synonyms (private and public) and table types.

**Snowflake.** Sequences and the clustering key (`CLUSTER BY` / `DROP
CLUSTERING KEY`).

**SQLite and libSQL.** Table and column `CHECK` (a change rebuilds the
table), `DESC` and collation in indexes, and virtual tables (FTS5, FTS4,
R\*Tree) as the `virtual_table` type, which is no longer synced as an
ordinary table.

**DuckDB.** `CHECK` (without names), expression indexes, sequences and types
(`ENUM`, `STRUCT`, alias, `LIST`, `MAP`, `UNION`).

**Firebird.** `CHECK` (unnamed `INTEG_n`), inactive indexes, domains (as a
type) and sequences (the current value does not make them differ).

**ClickHouse.** Skip indexes (all of them, including the text one), `CHECK`,
`ASSUME` (table option `assume:<name>`), projections (`PROJECTION` type) and
dictionaries (`dictionary` type).

**Cloud.**
- Spanner: `CHECK`, `STORING`, `DESC`, filtered indexes, `NULL_FILTERED`,
  interleaved, search and vector indexes, hidden columns and sequences.
- BigQuery: search and vector indexes.
- Databricks: Delta `CHECK` constraints.
- Trino, Dremio: nothing to compare.

**ODBC presets.**
- Db2 LUW: `CHECK`, `INCLUDE`, sequences, aliases, distinct and structured
  types.
- Db2 for z/OS: `CHECK`, sequences, aliases and distinct types.
- Db2 for i: `CHECK`, sequences and aliases.
- Informix, GBase: `CHECK`, sequences and synonyms.
- SQL Anywhere: `CHECK` and sequences.
- ASE, Teradata: `CHECK`.
- Vertica: `CHECK` and sequences.
- MonetDB: sequences.
- Netezza: sequences and synonyms.
- Dameng: `CHECK`, sequences, synonyms and object types.
- Altibase: `CHECK`, sequences and synonyms.
- CUBRID: serials and synonyms (from 11.2).
- Ingres: `CHECK`, sequences and synonyms.
- Mimer: `CHECK`, sequences, synonyms and domains.
- Exasol, Hive, Impala, Spark: nothing.

**Cassandra, ScyllaDB, Keyspaces.** Options of SAI, SASI and custom indexes,
types, materialized views and functions.

**MongoDB.** The `$jsonSchema` validator as a `CHECK` named `validator`, text
indexes as `FULLTEXT`, `2dsphere`, `2d`, `hashed` and wildcard, and the TTL,
`sparse`, `hidden`, collation and partial filter options. Views.

**Neo4j, Memgraph.** `UNIQUE`, `EXISTS`, `KEY` and `TYPE` constraints as index
types, and `FULLTEXT`, `VECTOR` and `POINT` indexes with their configuration.

**Elasticsearch, OpenSearch.** The analysis settings (`analysis`). To apply
them, the sync closes and reopens the index.

**Couchbase.** GSI indexes (they were not read before).

**CouchDB.** `validate_doc_update` as a `CHECK`.

**Milvus.** Each collection's fields (type, dimension, length, key role, nullability, default, analyzer), each vector's index (type, metric and parameters), the scalar indexes, the partition and clustering keys, the properties (TTL, `mmap`, the dynamic field), the shards, partitions and consistency, and the functions.

**Ahnlich.** Each store's dimension, its predicate indexes and its `kdtree` and `hnsw` indexes with their distance and settings.

**Qdrant.** Each collection's vectors (size, distance, datatype, `on_disk`), their HNSW and quantization settings, sparse vectors, the collection's replication, optimizer and strict-mode options, and the payload indexes with their type.

**Chroma.** Each collection's embedding (its size, once records exist), its vector index (HNSW, or the SPANN of an existing Chroma Cloud collection; the space and the parameters), the document and the metadata keys that have records, each key's inverted index (on or off), the sparse vectors of an existing Chroma Cloud collection, and the collection's metadata and embedding function.

**Pinecone.** Each index's type (vectors or documents), dimension, metric and vector type; where it runs (serverless, pod or BYOC, with cloud, region or environment, pod type, pods, replicas and shards); deletion protection; tags; read capacity; the hosted embedding model; the metadata fields indexed for filtering; and, in a document index, its declared fields (full-text search, store text, the dense and sparse embedding models).

**LanceDB.** Each table's columns with their Arrow types (vectors as `FLOAT[n]`, `FLOAT16[n]`, `DOUBLE[n]` or `UTINYINT[n]`), the unenforced primary key, and the vector, scalar and full-text indexes with their type, metric and parameters.

**HelixDB.** Each label's vector, equality (also unique), range, text and tenant indexes, found by probing because the API lists no indexes (a vector search error gives the dimension, the tenant property and the distance; a text search answers or says the index doesn't exist; a Cypher plan names equality and range indexes). Edge equality and range indexes can't be found: no plan shows them. Schema sync creates an index, drops one, or drops and recreates a changed one, each in its own request.

**Weaviate.** Each collection's properties (data type, tokenization, the three inverted indexes, nested properties), its vectors (named, with the vectorizer) and each vector's index (type, distance, `maxConnections`, `efConstruction`, quantization and its other settings), multi-tenancy and its automatic creation and activation, the inverted index, replication and sharding configurations, and the descriptions.

**OrientDB.** `COLLATE` and Lucene engine and metadata. Sequences no longer
differ by their current value.

**Cosmos DB.** Spatial, full-text and vector indexes.

**DynamoDB.** Index projections (`INCLUDE`, `KEYS_ONLY`).

**TDengine.** Tag indexes.

**Power BI.** Tables and columns (with their model types: `Int64`, `Decimal`,
`Double`, `String`, `DateTime`, `Boolean`, `Binary`, `Variant`), the key
column and the relationships as foreign keys, read by `database_schema` in one
metadata read; calculated columns say so. **Compare only**: the model is
read, never written, so no sync script is written for a model (the other
side's, if it takes one, is the target's driver's) and there is no **Modify…**. A model read with only `COLUMNSTATISTICS()` has
inferred types (see [Power BI](#power-bi-semantic-models)). Schema conversion
reads a model's types (`Int64` to bigint, `Decimal` to decimal(19,4), `Double`
to double, `String` to text, `DateTime` to timestamp, `Boolean` to boolean,
`Binary` to blob, `Variant` to text with a review note) and refuses to write
to one.

### What is not compared

What was tested against a real server:

- **With a real server:** PostgreSQL 16, TimescaleDB, CockroachDB 26.3,
  openGauss 7.0, H2 2.1, Materialize 26.43, YugabyteDB, RisingWave and CrateDB
  (temporary container); SQL Server (container with full-text); Oracle
  (except the Oracle Text and Spatial indexes, which the light image does not
  include); Spanner (emulator); DSQL (with PostgreSQL as a stand-in); SQLite,
  libSQL, DuckDB, Firebird and ClickHouse; MySQL 8.4, MariaDB 11.8, TiDB 7.5,
  StarRocks 4.1, GreptimeDB 1.2.1 and Manticore; MongoDB, Cassandra 5,
  ScyllaDB, Neo4j 5, Memgraph, OpenSearch, Qdrant 1.20, Chroma 1.4.4, Milvus 2.6, Ahnlich, Weaviate 1.41, HelixDB v0.0.19, Couchbase, CouchDB, OrientDB,
  DynamoDB Local, TDengine and the Cosmos DB emulator (which does not store
  its own index policies: Cosmos DB's spatial, full-text and vector indexes
  have unit tests only). Elasticsearch was tested through OpenSearch.
- **Unit tests only, implemented from the vendor's documentation and with no
  test server:** SAP HANA (the `CHECK_CONDITION` columns and those of the
  full-text views), Snowflake, BigQuery, Databricks, OceanBase, Databend, the
  Oracle Text and Spatial indexes, and all ODBC presets (Db2, Informix,
  GBase, SQL Anywhere, ASE, Teradata, Vertica, MonetDB, Netezza, Dameng,
  Altibase, CUBRID, Ingres and Mimer). In the ODBC ones the catalog SQL could
  not be verified against a server, and some columns remain unconfirmed:
  Netezza's views, Altibase's `V$SEQ`/`SYS_SYNONYMS_`, CUBRID's
  `db_serial`/`db_synonym` and Ingres's `iisynonyms`.

| Engine | What is missing | Reason |
|---|---|---|
| SQL Server | Primary key (clustered and options), column collation, table storage (compression, filegroups, partitions, memory-optimized, temporal), disabled indexes and `NOCHECK` constraints, full-text filegroup, search property lists as objects, statistics, CLR types, XML schema collections, partition functions | The comparison contract has no field to represent them. Explicit pending item: add them to the contract. |
| SQL Server | Recreating a memory-optimized table | It is not supported. Replacing a sequence used by a default, or a type used by a column, fails on the `DROP`. |
| Babelfish, Fabric | Almost everything | Babelfish compares types only; Fabric has nothing to compare. |
| PostgreSQL and compatibles | Index tablespaces, primary key storage parameters | Explicit pending item: they are not read. |
| PostgreSQL and compatibles | Replacing a type that a column uses | `DROP` + `CREATE` fails while the column uses it. |
| PostgreSQL and compatibles | `OWNED BY` of a new table's sequence | It is omitted from the script; the next comparison shows it. |
| openGauss | `DROP DOMAIN` | The engine does not allow it. |
| Greenplum, openGauss | `INCLUDE` | Greenplum: the version that supports it is not known. openGauss: it only has `ubtree` indexes. |
| H2 | `NULLS` order of indexes | Explicit pending item. |
| Redshift, Denodo | Everything in this list | There is nothing to compare. |
| Yellowbrick | Everything except sequences | Explicit pending item. |
| CrateDB | Adding a full-text index to an existing table | The engine does not allow it: a warning says the table has to be recreated. |
| MySQL, Aurora, Cloud SQL | `KEY_BLOCK_SIZE`, `ENGINE_ATTRIBUTE` | Explicit pending item. |
| MariaDB | Removing a column `CHECK` with `DROP CONSTRAINT` | It goes as part of the column's type. |
| TiDB | `DESC` in indexes, changing the clustered primary key | TiDB does not store the `DESC`. The clustered key cannot be changed with `ALTER`: a warning is given. |
| SingleStore | Changing `SHARD KEY`, `SORT KEY`, table type | They cannot be changed with `ALTER`: a warning is given. |
| GreptimeDB | Changing `analyzer` and `case_sensitive` of an index | The engine does not change them: a warning is given. |
| StarRocks, Doris, VeloDB | Materialized views of the rollup sync | Out of scope for this batch: explicit pending item. Index changes run as background jobs: a single `ALTER` that is retried every 2 s while the table is busy (10 minutes at most, it can be cancelled). |
| Oracle | Vector indexes (23ai), table partitioning, tablespace and index storage | Explicit pending item. |
| SAP HANA | — | No known gaps; pending testing against a server. |
| Snowflake | Indexes, search optimization, hybrid table indexes, `CHECK`, synonyms, types | Standard tables have no indexes, search optimization is a service, and Snowflake has no `CHECK`, synonyms or types. Hybrid table indexes: explicit pending item, they are not read. |
| SQLite, libSQL | Sequences, types | The engine does not have them. |
| DuckDB | `DESC` keys, synonyms, which user type a column uses | DuckDB discards the `DESC` and has no synonyms. Explicit pending item: which user type a column uses (DuckDB reports the expanded type). |
| Firebird | Which domain a column uses, array domains; replacing a used domain | Explicit pending item; the replacement fails and needs `ALTER DOMAIN`. |
| ClickHouse, Timeplus | Named collections (ClickHouse); constraints and projections (Timeplus) | Named collections belong to the server, not to a database. Timeplus has no constraints or projections. |
| Spanner | `DESC` columns of the primary key, change streams, property graphs, models, proto bundles | Explicit pending item. |
| BigQuery | `CHECK`, sequences, synonyms | The engine does not have them. |
| DSQL | Nothing known | — |
| Databricks | Bloom filter indexes | They are column metadata and Databricks considers them obsolete. |
| Trino, Dremio | Everything | There is nothing to compare. |
| Db2 for i, Informix, GBase | User-defined types | Db2 for i: they are not read. Informix and GBase: distinct and row types pending. |
| Db2 LUW | Array and row types | Explicit pending item. |
| SQL Anywhere, ASE, Teradata, Vertica | Domains (SQL Anywhere), `sp_addtype` types (ASE), UDTs (Teradata), projections (Vertica) | Explicit pending item: they are not read. |
| Netezza | `CHECK`, user types | The engine has no `CHECK` or UDTs. |
| CUBRID | `CHECK`, user types | The engine has no `CHECK` or UDTs. |
| Altibase, Ingres | User types | They have no SQL UDTs. |
| Dameng | Public synonyms | Explicit pending item. |
| Exasol, Hive, Impala, Spark | Everything | There is nothing to compare. |
| MongoDB | — | No known gaps in this batch. |
| Cassandra, ScyllaDB, Keyspaces | — | No known gaps in this batch. |
| Neo4j, Memgraph | Memgraph vector index capacity | The server reports a value that varies. |
| Elasticsearch, OpenSearch | Templates and ingest pipelines | Explicit pending item. |
| Couchbase | Search (FTS) indexes | They live in the Search service API, not in the GSI index one. |
| CouchDB | Views; changing or deleting a `validate_doc_update` | Views: explicit pending item. Changing or deleting needs `_rev`, so the sync only warns. |
| OrientDB | `min`, `max` and `regexp` of properties | Explicit pending item. |
| Cosmos DB | Applying changes to spatial, full-text and vector indexes | There is no statement to modify a container: the sync only warns. |
| Solr | Field types and `copyField` | Explicit pending item. |
| Qdrant | Changing the vectors, shards or WAL of a collection that exists | Qdrant 1.20 rejects or silently ignores those changes in `PATCH /collections/<name>`: the collection has to be created again and its points loaded again. The sync warns and touches nothing. |
| Chroma | Changing the space, the algorithm, `ef_construction`, the embedding's size or a key's index of a collection that exists | Chroma sets its index and schema when the collection is made, and its API changes none of them (`PUT /collections/<name>` takes the collection's metadata, its embedding function and a few index parameters). The collection has to be created again and its records copied; the sync warns and touches nothing. A collection can't be left without metadata either. |
| Pinecone | Changing the dimension, the metric, the vector type, where an index runs (serverless, pod or BYOC; cloud, region, environment), a pod's pods and shards, the metadata fields indexed for filtering, a document index's declared fields, and the model of an index that already has one | Pinecone's `PATCH /indexes/<name>` doesn't take them. The index has to be created again and its records loaded back (a migration does it): the sync leaves a warning and drops nothing. |
| LanceDB | A new NOT NULL column, a column that becomes NOT NULL, and changing or removing the primary key once set (or a key of several columns) | Lance adds a column as nulls because the rows already there have no value, can't stop a column that exists from accepting nulls, and keeps one unenforced single-column key per table that it doesn't change. The sync warns and touches nothing for them. |
| Milvus | Changing a field's type, dimension or element, the primary key and `autoID`, the partition or clustering key, nullability, default or analyzer, the shards, partitions and consistency, the functions, and turning the dynamic field off; dropping a field on Milvus 2.x | Milvus's REST API has no request that changes them (in place it changes a `VarChar`'s length, an `Array`'s capacity, properties and indexes, and turns the dynamic field on): the collection has to be created again and its entities loaded again, which a migration does. `collections/fields/drop` arrived in Milvus 3.0, and 2.x refuses it with the version. The sync warns and touches nothing. |
| Ahnlich | Changing the dimension of a store that exists | The dimension is fixed when the store is made. The sync warns and touches nothing, never dropping data: a migration copies the entries into a new store. |
| Ahnlich AI | Changing a store's models or whether it keeps its inputs (`STOREORIGINAL`) | Both are fixed when the store is made. The sync warns and touches nothing, never dropping data: a migration copies the entries into a new store. |
| Weaviate | Changing in place a property's type, tokenization or nested properties, turning an index on, removing a property or a vector, and changing a vector's index type, distance, `maxConnections`, `efConstruction` or vectorizer, multi-tenancy or the shards | Weaviate's `PUT /v1/schema/<Collection>` rejects them: they are fixed when the collection or the property is made. The script drops the collection and creates it again, and warns that its objects are lost (a migration copies them). |
| InfluxDB | Sync | It has no DDL: measurements and fields appear when writing. |
| IoTDB | Indexes and `CHECK` | The engine does not have them. |
| Redis, Valkey, Dragonfly | Keys | Keys are data, with no schema: only the search indexes are compared. |

### Sync: relational engines

| Engine | How a column changes | Limits | Tested against a server |
|---|---|---|---|
| PostgreSQL and compatibles (CockroachDB, Timescale, Yugabyte, AlloyDB, Aurora, EDB, Kingbase…) | `ALTER COLUMN … TYPE … USING`, `SET/DROP NOT NULL`, `SET/DROP DEFAULT`. Views that use the column are recreated around the change. | — | PostgreSQL 16 |
| Redshift | `ALTER COLUMN … TYPE`, only for a varchar's length | nullability | no |
| CrateDB, RisingWave, Materialize | adding and dropping columns only | types | no |
| Denodo | — | none: base views are defined in Denodo | — |
| H2 | `SET DATA TYPE` | — | no |
| DSQL | `ADD COLUMN`, `DROP COLUMN`, `DROP NOT NULL`, defaults, `ASYNC` indexes | types, NOT NULL, primary key, foreign keys | yes, with PostgreSQL as a stand-in |
| SQL Server, Azure SQL, Babelfish | `ALTER COLUMN … [NOT] NULL`. The default (named constraint) and the indexes on the column are removed and put back. | — | SQL Server 2022 (the full script, statement by statement) |
| Fabric | adding and dropping columns only | types | no |
| MySQL, MariaDB, TiDB, OceanBase, SingleStore, Aurora/Cloud SQL | `MODIFY COLUMN` with the whole column | — | no |
| StarRocks, Doris, VeloDB | `MODIFY COLUMN` | asynchronous changes (a warning is given) | no |
| Manticore | adding and dropping columns only | types | no |
| Oracle, Dameng | `MODIFY (…)` | — | Oracle |
| Firebird | `ALTER COLUMN … TYPE`, `SET/DROP NOT NULL`. Unnamed keys (`INTEG_n`) are looked up and dropped. | — | yes |
| SAP HANA | `ALTER (<column>)` | — | no |
| SQLite, libSQL | The table is rebuilt: new table, copy, drop and rename. Adding columns is done in place. | — | libSQL |
| DuckDB | `ALTER COLUMN … TYPE`, nullability and defaults in place | Keys and constraints: the table is rebuilt, and it fails if other tables reference it. | yes |
| Snowflake | `SET DATA TYPE` (widening only), nullability | Defaults of existing columns: no. Indexes: no (UNIQUE only). | no |
| BigQuery | `SET DATA TYPE` (widening only), `DROP NOT NULL`, defaults | New NOT NULL columns (they come in as NULLABLE), changing to NOT NULL, indexes | no (the emulator does not apply the ALTERs) |
| Databricks | `ALTER COLUMN … TYPE` (widening only) | New NOT NULL or identity columns. Dropping columns needs *column mapping* (a warning is given). | no |
| Athena | Iceberg: `ADD COLUMNS`, `DROP COLUMN`, `CHANGE COLUMN`. External: `ADD/CHANGE COLUMN`, drop only in CSV. | NOT NULL, defaults, keys, indexes, partition columns | no |
| Spanner | `ALTER COLUMN <whole column>` | Primary key and its columns. Types: only STRING↔BYTES and lengths. | emulator |
| Trino, Starburst | `SET DATA TYPE`, `DROP NOT NULL`, `ADD/DROP COLUMN` (depends on the connector) | changing to NOT NULL, defaults | Trino |
| Presto | adding and dropping columns only | types, nullability, defaults | yes |
| ClickHouse | `MODIFY COLUMN` (nullability = `Nullable(T)`), skip indexes with `MATERIALIZE` | engine, ORDER BY, PARTITION BY, key | yes |
| Timeplus | add columns, indexes, comment and TTL | dropping or changing columns | yes |
| TDengine | `ADD/DROP/MODIFY COLUMN` and tags (MODIFY only to widen) | first time column, subtables | yes |
| Dremio (Iceberg) | `ADD COLUMNS`, `DROP COLUMN`, `ALTER COLUMN` (widening only) | partitions, non-Iceberg sources | yes |
| Phoenix | adding and dropping columns only | types, key (row key) | yes |
| ODBC presets | Depends on the engine: Db2 (`SET DATA TYPE`, with `REORG`), Sybase and Zen (`MODIFY`), Informix (`MODIFY (…)`), Teradata, Exasol, Vertica, MonetDB, Hive/Impala/Spark, etc. Those that do not modify columns only add and drop. | Db2 for z/OS does not change nullability. Hive and Spark have their own limits. | no |
| NetSuite | — | none: SuiteAnalytics Connect is read-only | — |

### Sync: other engines

| Engine | What it syncs | Limits | Tested against a server |
|---|---|---|---|
| Cassandra, ScyllaDB, Keyspaces | tables, columns (add and drop), indexes, options | column type, primary key (the table has to be recreated) | Cassandra and ScyllaDB |
| MongoDB | collections, views, indexes, validator, TTL | capped, time series and clustered are set at creation | yes |
| Couchbase | collections, GSI indexes | maxTTL | yes |
| Cosmos DB | create and drop containers | Partition key, unique keys, index policy, TTL and RU/s: they are changed from the portal or the Azure CLI. | no |
| CouchDB | new Mango indexes and design docs | deleting or changing an index or design doc | yes |
| DynamoDB | tables, global indexes | Key schema: the table has to be recreated. Local indexes: no. | DynamoDB Local |
| OrientDB | classes, properties, indexes | EXTENDS | yes |
| Solr | collections, fields (with a reindex warning) | uniqueKey, configSet, shards | standalone and SolrCloud |
| Qdrant | collections (create, drop) and payload indexes (created, dropped, and a changed one dropped and made again); in one `PATCH`, a vector's `on_disk`, HNSW and quantization, a sparse vector's modifier and index, and the collection's replication, write consistency, read fan-out, payload on disk, HNSW, optimizers, quantization and strict mode | adding or removing a vector or a sparse vector; a vector's size, distance, datatype or multivector setting; unnamed ↔ named vector; `shard_number`, `sharding_method` and WAL: they need the collection created again, so the sync warns | Qdrant 1.20.2 |
| Chroma | collections (create, drop) and, with `PUT /collections/<name>`, the collection's metadata (whole), its embedding function and the index parameters Chroma allows (HNSW's `ef_search`, `max_neighbors`, `num_threads`, `resize_factor`, `sync_threshold` and `batch_size`; on an existing Chroma Cloud collection, SPANN's `ef_search` and `search_nprobe`). Metadata keys need no request: Chroma declares none | the space, the algorithm, `ef_construction` and the rest of the index, the embedding's size and a key's index: they need the collection created again, so the sync warns | Chroma 1.4.4 |
| Pinecone | indexes (create, drop); in one `PATCH /indexes/<name>`: deletion protection, tags, a pod's replicas and pod type, the read capacity of a serverless or BYOC index, and the hosted model's field map and parameters (or one added to an index without a model); document indexes too (API 2026-07) | what needs the index created again (see "What is not compared"): the sync warns | against Pinecone's 2026-04 and 2026-07 OpenAPI specs and an in-crate stand-in; Pinecone Local for vector indexes; never the real service |
| LanceDB | tables (create, drop); in place, columns added (as nulls), dropped and retyped (the values are cast, and it fails if one doesn't fit), a column that takes nulls, the unenforced key set where there was none, and indexes (dropped and made again) | a NOT NULL change, a change of key | yes (local folder) |
| Milvus | collections (create, drop); in place, adding a field (one that takes nulls or has a default), dropping a field (3.0), widening a `VarChar` or an `Array`, creating and dropping indexes (a vector index only changes with the collection released: the script releases it first and loads it again at the end), setting and dropping properties (`mmap` too, with a release and reload) and turning the dynamic field on | a field's type, dimension, element, key role, partition or clustering key, nullability, default or analyzer; the primary key and `autoID`; turning the dynamic field off; shards, partitions, consistency; functions: they need the collection created again, so the sync warns | Milvus 2.6.27; dropping a field is 3.0 only (2.x refuses it with the version) |
| Ahnlich | stores (create, drop); predicate indexes (created, dropped) and `kdtree` and `hnsw` indexes (created, dropped, and an HNSW whose settings change dropped and made again: the entries don't change) | the dimension (it is fixed when the store is made: a warning); the value's fields, which have no schema | Live |
| Ahnlich AI | stores (create, drop); predicate indexes (created, dropped) and the store's algorithm indexes, its `algorithm_indexes` option (`kdtree` and `hnsw` created, dropped, and an HNSW whose settings change dropped and made again: the entries don't change) | the query and index models and `STOREORIGINAL` (fixed when the store is made: a warning); the value's fields, which have no schema | Live (`all-minilm-l6-v2`) |
| Weaviate | collections (create, drop); new properties; a property's inverted index turned off; in one `PUT` of the collection, descriptions, a new named vector, a vector index's mutable settings (`ef`, `flatSearchCutoff`, quantization…), the inverted index (BM25, stop words), replication and the tenants' automatic creation and activation | what Weaviate can't change in a collection that exists (a property's type, tokenization or nested properties, an index turned on, a removed property or vector, a vector's index type, distance, `maxConnections`, `efConstruction` or vectorizer, multi-tenancy, the shards): the script drops the collection and creates it again, with a warning that its objects are lost | Weaviate 1.41 |
| ksqlDB | streams, tables, add columns | dropping or changing columns, key | yes |
| Elasticsearch, OpenSearch | new fields, replicas, aliases | Field type, dropped fields and shards: reindexing is needed. | yes |
| Neo4j, Memgraph | indexes and constraints | properties are not declared | yes |
| IoTDB | new and dropped series | type, encoding, compression | yes |
| KDB+ | tables in memory: create, drop, add and drop columns, casts, key (`xkey`) | partitioned and splayed tables (refused); no cast between some types (`guid`, general lists: left as a warning); views and functions | yes |
| Redis, Valkey, Dragonfly | search indexes: create, drop, and a changed one (fields, prefixes, vector index settings) made again: `FT.DROPINDEX` keeps the documents and `FT.CREATE` indexes them again | keys (data, with no schema: a change that includes one is refused); Redis and Dragonfly keep indexes in database 0 only | Redis 8 and valkey-search |

No sync (the comparison works all the same):

- **etcd:** it has no schema, only keys with values. To move data, use copy
  or export. Redis, Valkey and Dragonfly sync their search indexes only (see
  the table above); their keys are moved the same way.
- **Flight SQL:** it is a protocol, not an engine; connect with the driver of
  the database behind it.
- **Drill:** it queries files; its tables are created with `CREATE TABLE AS`
  and have no columns to modify.
- **InfluxDB:** measurements and their fields appear when writing and are not
  modified with DDL.
- **Neptune:** it has no user-defined schema.
- **Denodo and NetSuite:** the reasons are in the relational engines table.

### Deleting in the comparison

"Delete" drops an index, column, foreign key, `CHECK`, primary key, table or
object (view, procedure, function, trigger, sequence…) on one side without
having to pass the change from the other. Like the arrows, it only modifies
the in-memory copy; the `DROP` comes out in the "Sync" script. Before running,
the dialog looks up what depends on each object being dropped, on the side
where it is dropped and only in engines with `supports_dependencies`. The
lookup is asynchronous and does not block the button. If it fails, the dialog
says it couldn't check the dependencies of the items being deleted and lets you run anyway.
Confirmed and probable dependents count as breakages; those from dynamic SQL
are shown separately, and if something could not be read, the list is marked
as incomplete.

What was tested: the test builds the changes the way the screen builds them,
runs the script, reads both sides again and verifies that the difference is
gone.

| Engine | Tested against a server | What cannot be dropped | Reason |
|---|---|---|---|
| PostgreSQL 16 | yes | nothing of what was tested | index, column, FK, `CHECK`, PK, referenced table, views, triggers, overloaded functions, procedures |
| CockroachDB 26.3 | yes | primary key | it requires every table to have one: it rejects `DROP CONSTRAINT` of the PK without adding another in the same transaction. The script keeps it and warns "CockroachDB doesn't allow a table without a primary key: {0} keeps its own.". |
| SQL Server | yes (2022) | view or function `WITH SCHEMABINDING` that uses the column or table; column used by a computed column | SQL Server rejects the `DROP`. The dependency check should show the first; the second is not covered by the generator. Babelfish and Fabric were not tested. |
| MySQL 8, MariaDB 11 | yes | index that an FK needs; column of a multi-column `CHECK` | MySQL gives error 3959 and MariaDB 1054; the server rejects the `DROP`. The screen removes only the column, so the script fails. A single-column `CHECK` is removed by the server along with it. Column used by an FK: untested. |
| Oracle (Free 23) | yes | packages; Oracle Text and Spatial domain indexes (untested) | packages are not loaded in the comparison and have no `DROP`. The `slim` image has neither Text nor Spatial. Unnamed `CHECK`s and FKs are dropped by looking up the system name (`SYS_C…`) with a PL/SQL block. |
| SQLite | yes | routines (they do not exist) | dropping a column, `CHECK` or FK rebuilds the table (with a warning). A trigger on a rebuilt table is lost: explicit pending item, it has to be recreated in the comparison layer or warned about. libSQL uses the same rebuild and was not checked. |
| MongoDB | yes | fields; foreign keys, triggers and routines do not exist; the `_id` PK is not changed | documents have no fixed schema, dropping a field only gives a warning. A view appears twice in the model (as a `view`-type table and as an object); dropping either removes both. |
| Elasticsearch | yes (8.15.3); OpenSearch untested | mapping fields; custom analysis | it requires reindexing, left as a warning. It has no internal indexes, PK, FK, `CHECK`, views, routines or triggers. The whole index and the description can be dropped. |
| Rest of the engines | no | unverified | the `DROP` comes from the common generator or each engine's `drop_other`. There is no test against a server. |

Explicit pending items:

- **`CHECK`s and indexes of a dropped column** in the common generator
  (`alter.rs`, shared contract): only SQL Server removes them along with the
  column. MySQL and Oracle probably fail the same way with a `CHECK`; untested.
- **Views that depend on a table that loses a column:** they are dropped and
  recreated, and if the view uses that column the recreation fails.
- **CockroachDB primary key:** changing it generates `DROP CONSTRAINT` +
  `ADD PRIMARY KEY` in two statements, which probably fails all the same. Its
  form is `ALTER PRIMARY KEY USING COLUMNS`; untested.
- **Explorer and generated scripts:** the explorer's "Delete" and the `DROP`
  section of the generated scripts still write the old `DROP` of triggers and
  overloaded functions in PostgreSQL.
- **Elasticsearch:** removing the description replaces the whole `_meta`.

### Sync: table and column comments

A comment that is added, changed or removed in the source is carried to the
target, including that of a column that the same sync adds. Each engine
writes it with its own syntax (the contract: `alter::sync_script_with_comments`;
without it, `COMMENT ON`).

| Engine | How it is written | Tested against a server |
|---|---|---|
| SQL Server, Azure SQL, Babelfish | `MS_Description` extended property: `sp_addextendedproperty` or `sp_updateextendedproperty` if it already exists; `sp_dropextendedproperty` when removing it | SQL Server 2022; Babelfish (the three statements) |
| PostgreSQL and compatibles, Oracle, Firebird, DuckDB, Snowflake, SAP HANA, Db2, Exasol and the others with `COMMENT ON` | `COMMENT ON TABLE` / `COMMENT ON COLUMN` | PostgreSQL 16 |
| MySQL, MariaDB, TiDB, OceanBase, SingleStore, Aurora/Cloud SQL, StarRocks, Databend | Column: `MODIFY COLUMN … COMMENT`. Table: `ALTER TABLE … COMMENT =` | MySQL 8, MariaDB 11, StarRocks |
| Doris, VeloDB | Table: `ALTER TABLE … MODIFY COMMENT` | no |
| GreptimeDB | `COMMENT ON TABLE` / `COMMENT ON COLUMN` (its `MODIFY COLUMN` only changes the type) | yes |
| CUBRID (ODBC) | Column: `MODIFY`. Table: `ALTER TABLE … COMMENT =` | no |
| Hive, Impala, Spark (ODBC) | Column: `CHANGE COLUMN` (Spark: `ALTER COLUMN … COMMENT`). Table: `SET TBLPROPERTIES ('comment' = …)` | no |
| Vertica (ODBC) | Table: `COMMENT ON TABLE` | no |
| Cassandra, ScyllaDB | The table's `comment` option; when removing it, `comment = ''` | Cassandra 5 |
| ClickHouse, Trino, Athena, BigQuery, Databricks, TDengine, Elasticsearch | Each engine's own (see its row in the tables above) | depends on the engine |

No comment sync:

- **Fabric Warehouse:** it has no extended properties.
- **Manticore, Spanner, Phoenix, SQLite, libSQL:** the engine has no comments
  that can be written with SQL. Phoenix shows the catalog's `REMARKS`, but has
  no statement to change them.
- **Vertica (ODBC), columns:** `COMMENT ON COLUMN` comments projection
  columns, not table columns.
- **ODBC presets without `COMMENT ON` or inline comments** (Sybase ASE,
  Informix, Ocient, Virtuoso, IRIS, Zen, OpenEdge, Machbase, SQream, Access,
  dBase, NuoDB, HeavyDB, Ignite, generic ODBC): they are not written.
  Explicit pending item for those that have their own syntax: it has to be
  confirmed against each server, and there are no containers to do it.

## Configuration compare

[Configuration compare](config-compare.md) is in every engine that reports
its configuration through its SQL, its API or its protocol: all of those in
the tables below. It reads the settings (with the engine's own description,
default, source and restart flag where it gives them), the extensions,
plugins or modules and the version. The script column is what **Generate
script to match…** writes for that engine. *Yes* means every setting the
engine lets a statement change has one; *partial* means some of them go in a
warning (a comment in the script: the file, flag, console or API request
that changes them); *warnings only* means the script has no statements. A
script that has only warnings still opens in a query tab, with them as
comments. Secrets are hashed in every engine.

### PostgreSQL family

| Engine | What it reads | Script |
|---|---|---|
| PostgreSQL, TimescaleDB, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry, Greengage, KingbaseES, openGauss | `pg_settings` (context, source, `pending_restart` on 9.5+), the database's encoding, collation and connection limit, `ALTER DATABASE … SET` values (`pg_db_role_setting`), extensions (`pg_extension`) | Yes: `ALTER SYSTEM SET` / `RESET` + `pg_reload_conf()`, `ALTER DATABASE … SET` / `RESET`, `CREATE` / `ALTER … UPDATE TO` / `DROP EXTENSION`. On managed services (RDS, Aurora, Cloud SQL, AlloyDB) a warning says the parameters change from the parameter group or the flags. |
| Yellowbrick | The same catalogs, without `pending_restart` | Partial: `ALTER SYSTEM`; its `ALTER DATABASE` only sets the connection limit |
| CockroachDB | Cluster settings, the default zone configuration, the database's zone configuration, its `ALTER DATABASE … SET` values and multi-region options. No extensions. `ALTER ROLE ALL` defaults are not read | Yes: `SET` / `RESET CLUSTER SETTING`, `ALTER RANGE default` and `ALTER DATABASE … CONFIGURE ZONE`, `ALTER DATABASE … SET`, region statements |
| RisingWave | System parameters, session parameters, the database's barrier interval, checkpoint frequency and resource group | Yes: `ALTER SYSTEM SET`, `ALTER DATABASE … SET` (those three options; an Enterprise feature) |
| Materialize | `SHOW ALL`: system and session parameters | Partial: `ALTER SYSTEM SET` / `RESET` needs the superuser (`mz_system`); Materialize Cloud raises limits through support |
| CrateDB | `sys.cluster.settings`, flattened | Partial: `SET GLOBAL PERSISTENT` / `RESET GLOBAL`; settings that need a restart go to a `crate.yml` warning |
| Aurora DSQL | `pg_settings` (`SHOW ALL` if refused) | Partial: `ALTER SYSTEM` for the parameters DSQL manages; the rest is AWS's |
| Redshift | `SHOW ALL` (what the parameter group gave this session) | No: see below |
| H2 | `INFORMATION_SCHEMA.SETTINGS`, the JVM's properties | No: see below |
| Denodo | Its version only | No: see below |
| Cloud Spanner | Instance (configuration, edition, nodes, processing units, autoscaling, backup schedule) and the database's options. No version | Partial: `ALTER DATABASE … SET OPTIONS`; the instance's changes are `gcloud` commands in warnings |

### SQL Server family

| Engine | What it reads | Script |
|---|---|---|
| SQL Server, Managed Instance, Azure SQL Edge (native and legacy-TLS driver) | `sys.configurations` (dynamic, advanced, configured vs in use), global trace flags as extensions, `SERVERPROPERTY`; the database's scoped configurations, `ALTER DATABASE` options and Query Store options | Yes: `sp_configure` + `RECONFIGURE`, `DBCC TRACEON` / `TRACEOFF`, `ALTER DATABASE SCOPED CONFIGURATION`, `ALTER DATABASE … SET`, `SET QUERY_STORE` |
| Azure SQL Database, SQL database in Fabric | The database's only (no server configuration), plus edition, service objective and maximum size | Partial: the database's statements, `MODIFY (EDITION …)`; `sp_configure` and trace flags are left out with a warning |
| Fabric warehouse, Synapse | The database's only | Partial: as above; Fabric has no trace flags either |
| Babelfish | PostgreSQL's `pg_settings` and `pg_extension` through the T-SQL endpoint; no per-database settings | Partial: `sp_babelfish_configure … 'server'` for its own options; PostgreSQL's go in warnings as `ALTER SYSTEM`, to run from PostgreSQL's port |

### MySQL family

| Engine | What it reads | Script |
|---|---|---|
| MySQL, Percona | `performance_schema.global_variables` + `variables_info` + `persisted_variables` (`SHOW GLOBAL VARIABLES` before 8.0), plugins, components | Yes: `SET PERSIST` / `PERSIST_ONLY`, `RESET PERSIST`, `INSTALL` / `UNINSTALL COMPONENT`, `UNINSTALL PLUGIN` |
| MariaDB | `information_schema.SYSTEM_VARIABLES`, plugins | Partial: `SET GLOBAL`; read-only variables go to a `my.cnf` warning |
| Aurora MySQL, Cloud SQL for MySQL | As MySQL | Warnings only: each `name = value` for the parameter group or the instance's flags |
| TiDB | System variables, `SHOW CONFIG` of TiDB, TiKV, PD and TiFlash | Partial: `SET GLOBAL`, `SET CONFIG tikv` / `pd` / `tiflash`; TiDB's own configuration goes to a `tidb.toml` warning |
| StarRocks | FE configuration, `be_configs`, variables, plugins | Partial: `ADMIN SET FRONTEND CONFIG`, `UPDATE information_schema.be_configs`, `SET GLOBAL`; restart-only settings go to `fe.conf` / `be.conf` warnings |
| Doris, VeloDB | FE and BE configuration, variables, plugins | Partial: `ADMIN SET ALL FRONTENDS CONFIG`, `SET GLOBAL`; BE configuration is a warning with the HTTP request |
| OceanBase | `SHOW PARAMETERS`, global variables | Yes: `ALTER SYSTEM SET`, `SET GLOBAL` |
| SingleStore | Global variables, version | Partial: `SET GLOBAL`; the rest is `sdb-admin`, in a warning |
| Databend | `system.settings`, `system.configs` | Partial: `SET GLOBAL` / `UNSET GLOBAL`; the configuration file goes in a warning |
| Manticore | `SHOW VARIABLES`, `SHOW SETTINGS`, plugins, Buddy plugins | Partial: `SET GLOBAL`, `CREATE` / `DELETE BUDDY PLUGIN`; the configuration file goes in a warning |
| GreptimeDB | Version, storage engines and the database's TTL; its configuration is only served over HTTP (`/config`) | Partial: the database's properties only |

Every MySQL-family engine also compares the database's own properties
(character set, collation, read only, encryption, comment, TTL…) and writes
them with `ALTER DATABASE`.

### Oracle, SAP HANA and Firebird

| Engine | What it reads | Script |
|---|---|---|
| Oracle, Autonomous Database | `V$SYSTEM_PARAMETER` (`V$PARAMETER` if refused), valid values, `V$SPPARAMETER`, database modes; options, registry components and SQL patches as extensions; in a PDB, its modifiable parameters | Partial: `ALTER SYSTEM SET … SCOPE=BOTH` (`SPFILE` when a restart is needed), `ALTER SYSTEM RESET`, `ALTER DATABASE`; log mode, character sets, options and patches are warnings |
| SAP HANA, HANA Cloud | `M_INIFILE_CONTENTS` (file, section, key, layer), parameter properties, plugins | Partial: `ALTER SYSTEM ALTER CONFIGURATION … SET` / `UNSET … WITH RECONFIGURE` (system or database layer); plugins (`hdblcm`) are a warning |
| Firebird | `RDB$CONFIG` (4+), database properties (page size, dialect, ODS, buffers, sweep, forced writes…), UDR modules and UDF libraries | Partial: `ALTER DATABASE` (character set, linger, SQL SECURITY, publication); server parameters go to `firebird.conf` / `databases.conf`, some database properties to a `gfix` switch |

### ODBC presets

| Engine | What it reads | Script |
|---|---|---|
| Db2 LUW | `DBMCFG`, `DBCFG`, the profile registry, edition and features, federation wrappers | Yes: `ADMIN_CMD('UPDATE DBM CFG / DB CFG …')` |
| Db2 for i | System values, licensed products, PTF groups | Yes: `CHGSYSVAL` through `QSYS2.QCMDEXC` |
| Db2 for z/OS | Subsystem parameters (DSNZPARM) | No: they are assembled into a module, not set by a statement |
| SAP ASE | `sysconfigures` + `syscurconfigs`, `sp_dboption` | Yes: `sp_configure`, `sp_dboption` |
| SQL Anywhere | `sa_eng_properties`, the database's PUBLIC options | Yes: `sa_server_option`, `SET OPTION PUBLIC.…` |
| Informix, GBase 8s | `sysmaster:sysconfig`, the database's logging mode, DataBlade modules | Yes: `task('onmode', 'wf', …)`, `task('alter logmode', …)` |
| Vertica | `CONFIGURATION_PARAMETERS`, licenses, libraries | Yes: `ALTER DATABASE DEFAULT SET` / `CLEAR PARAMETER` |
| Exasol | `EXA_PARAMETERS` | Yes: `ALTER SYSTEM SET` |
| Teradata | `DBC.DBCInfoV`, the database's space, fallback and map | Partial: `MODIFY DATABASE` |
| Altibase, Machbase | `V$PROPERTY` | Yes: `ALTER SYSTEM SET` |
| Dameng | `V$DM_INI` | Yes: `SP_SET_PARA_VALUE` and its kin |
| Hive, Cloudera, Spark, Kyuubi, Impala | The session's view (`SET -v`, `SET ALL`), with a note | Partial: `SET`, which lasts the session only (a warning says so) |
| Virtuoso | `virtuoso.ini` through `cfg_item_value`, VAD packages | Yes: `cfg_write` |
| CUBRID | `GET SYSTEM PARAMETERS` | Yes: `SET SYSTEM PARAMETERS` |
| NuoDB | `SYSTEM.PROPERTIES` | Yes: `SET SYSTEM PROPERTY` |
| SQream | `sqream_catalog.parameters` | Yes: `ALTER SYSTEM SET` / `RESET` |
| MonetDB, SAP MaxDB, OpenEdge, Ingres, Apache Ignite 2 | `sys.environment`, `ACTIVECONFIGURATION`, `_DbParams` / `_Startup`, `iidbcapabilities`, `SYS.CONFIGURATION` | No: see below |

### Analytical

| Engine | What it reads | Script |
|---|---|---|
| ClickHouse | `system.server_settings` (restart flag), the profile's `system.settings`, MergeTree settings, `system.databases` | Partial: `ALTER SETTINGS PROFILE default MODIFY SETTINGS` (24.12+), `ALTER DATABASE … MODIFY SETTING`; `config.xml` settings go as a `config.d` XML fragment in a warning |
| Timeplus Proton | As ClickHouse, without MergeTree settings | Warnings only: a `users.xml` fragment |
| Snowflake | `CURRENT_VERSION`, edition (ORGADMIN only), `SHOW PARAMETERS IN ACCOUNT` / `IN DATABASE`, Native Apps as extensions | Yes: `ALTER ACCOUNT` / `ALTER DATABASE … SET` / `UNSET`, `ALTER APPLICATION … UPGRADE`, `DROP APPLICATION`; installing an app is a warning |
| Databricks, Azure Databricks | SQL warehouse (REST), `SET -v`, workspace SQL configuration (admin), the catalog's `DESCRIBE CATALOG EXTENDED` | Partial: `ALTER CATALOG … PREDICTIVE OPTIMIZATION` / `OWNER TO`; the warehouse and workspace are warnings with the REST request. Reading starts a stopped warehouse, which costs |
| Trino, Presto, Starburst | `SHOW SESSION`, the catalog's properties (database scope), catalogs as extensions | Partial: `SET` / `RESET SESSION` (session only; a warning says where to make it stay), `DROP CATALOG` (Trino, Starburst). `etc/config.properties` isn't readable |
| Dremio | `sys.version`, `sys.options`, `sys.boot`, sources' policies, sources as extensions | Partial: `ALTER SYSTEM SET` / `RESET`; boot options go to `dremio.conf` lines, source policies to a REST request in warnings |
| Apache Drill | `sys.drillbits`, `sys.version`, `sys.options`, `sys.boot`, storage plugins. No per-database settings | Partial: `ALTER SYSTEM SET` / `RESET`; boot options go to `drill-override.conf`, plugins to a warning |
| BigQuery | `datasets.get`, `INFORMATION_SCHEMA.EFFECTIVE_PROJECT_OPTIONS`, edition from reservations. No version | Yes: `ALTER PROJECT SET OPTIONS`, `ALTER SCHEMA … SET OPTIONS` / `SET DEFAULT COLLATE` |
| Athena | `GetWorkGroup`, engine version, data catalogs, `GetDatabase` | Partial: `ALTER DATABASE … SET DBPROPERTIES`; the workgroup is an `aws athena update-work-group` warning |
| Power BI | Workspace capacity (SKU, state, region), license, the model's settings. Tenant settings need a Fabric admin | No: see below |

### Embedded and time series

| Engine | What it reads | Script |
|---|---|---|
| DuckDB | `pragma_version`, `duckdb_settings()`, `duckdb_extensions()`, the attached database | Partial: `SET GLOBAL` / `RESET GLOBAL`, `INSTALL` + `LOAD`, `UPDATE EXTENSIONS`; settings that need a restart and removing an extension are warnings |
| SQLite | `sqlite_version`, the file's and the connection's `PRAGMA`s, `compile_options`, `pragma_module_list` | Partial: `PRAGMA x = v` in a safe order (journal mode first, `VACUUM` after page size and auto vacuum, WAL last); encoding, per-connection pragmas and `load_extension` are warnings |
| libSQL (sqld) | As SQLite, over Hrana, and `/version` | Partial: only `user_version`, `foreign_keys` and `defer_foreign_keys`; sqld refuses the rest |
| Flight SQL | `GetSqlInfo` always. Behind GizmoSQL (DuckDB) DuckDB's reads; behind Dremio `sys.options`; behind InfluxDB 3 and other DataFusion servers `SHOW ALL VERBOSE` | Partial: DuckDB's and Dremio's statements; DataFusion's is a warning (`--datafusion-config`); other engines have none |
| Phoenix | Avatica `databaseProperties` and HBase's configuration from the Master's web UI (a note if it isn't reachable) | No: see below |
| Apache Avatica (generic) | JDBC metadata, with a note | No: see below |
| kdb+ | `.z.K`, `.z.k`, system commands (`\g \T \P \o \z \e \W \c \C \t \s \p \E \w`), command-line flags | Partial: one `\key value` per line (range checked); restart-only settings, `\w` (it only goes up), `\p` and `\E` are warnings |
| TDengine | `server_version()`, `SHOW GRANTS` (edition), `SHOW DNODE … VARIABLES` of the first dnode (a note when there are more), `ins_databases` | Partial: `ALTER ALL DNODES 'k' 'v'`, `ALTER DATABASE`; options fixed at creation, `taos.cfg` and Cloud are warnings |
| Apache IoTDB, TimechoDB | `SHOW VERSION`, `SHOW VARIABLES`, databases with their TTL, UDFs and pipe plugins | Yes: `SET CONFIGURATION` (2.x; restart-only items are written to `iotdb-system.properties`), `SET` / `UNSET TTL`, `ALTER DATABASE … WITH`, `DROP FUNCTION` / `DROP PIPEPLUGIN`. 1.3 and older have no `SET CONFIGURATION`: a warning |
| InfluxDB 1 | `SHOW DIAGNOSTICS` configuration sections, `/ping`, retention policies | Partial: `ALTER RETENTION POLICY`; the server's goes in `influxdb.conf` / `INFLUXDB_*` warnings |
| InfluxDB 2 | `/api/v2/config` (operator token; else a note), `/health`, bucket retention | Partial: the bucket's `PATCH` request as text; the server's are `--flag` / `INFLUXD_*` warnings |
| InfluxDB 3 | `/ping`, `system.nodes` `cli_params` (what was given to `influxdb3 serve`), `df_settings`, plugin files, retention | Partial: the `PUT /api/v3/configure/database` request as text; the server's are `--flag` / `INFLUXDB3_*` / `--datafusion-config` warnings |
| ksqlDB | `/info`, `SHOW PROPERTIES`, user UDFs, UDAFs and UDTFs (up to 40) | Partial: `ALTER SYSTEM 'k'='v'` for editable properties (needs the shared runtime); the rest is `ksql-server.properties` in warnings |

### Document and key-value

| Engine | What it reads | Script |
|---|---|---|
| MongoDB (Community, Enterprise, Atlas), Cosmos DB for MongoDB | `buildInfo` (modules), `getCmdLineOpts`, `getParameter`, `getClusterParameter`, feature compatibility version, the database's profile | Partial: `setParameter`, `setClusterParameter` (the names it accepts), `setFeatureCompatibilityVersion`, `profile`; startup options go to a `mongod.conf` warning. On Atlas and Cosmos DB the managed note applies |
| FerretDB | `getParameter` (four fixed values) | No: see below |
| Amazon DocumentDB | Reads, with a note | No: see below |
| Redis, Valkey, Dragonfly, KeyDB, Redis Stack | `CONFIG GET *`, `INFO server`, `MODULE LIST` | Partial: `CONFIG SET` + `CONFIG REWRITE`, `MODULE UNLOAD`; immutable and protected settings, `replicaof` and managed services are warnings |
| etcd | Maintenance status, `/version`, `/debug/vars` (flags), `/metrics` (quota, feature gates), auth status | Partial: enabling and disabling auth; every flag is a `--flag=value` warning |
| CouchDB | `GET /`, `_node/_local/_config`, `_membership`; per database `_revs_limit`, `_purged_infos_limit`, `q`, `n`, `partitioned` | Yes: `PUT` / `DELETE _node/_local/_config/…`, `PUT /{db}/_revs_limit` and `_purged_infos_limit` (`q`, `n` and `partitioned` are read-only) |
| Couchbase | `/pools`, `/pools/default`, the settings endpoints, the bucket (Enterprise endpoints are skipped on Community) | No: see below |
| DynamoDB | `DescribeLimits`, region, and per table `DescribeTable`, TTL, point-in-time recovery, Contributor Insights | Yes: one `ALTER TABLE "t" { … }` per table (`UpdateTable`, `UpdateTimeToLive`, `UpdateContinuousBackups`, `UpdateContributorInsights`). Account quotas are read-only |
| Azure Cosmos DB (NoSQL) | The account (consistency, regions, multi-write, limits; read-only), the database's throughput, and per container indexing, TTL, analytical TTL, computed properties, geospatial, full-text and change feed policies, throughput | Yes: `ALTER DATABASE "db" { … }`, `ALTER CONTAINER "c" { … }`. The partition key, unique keys, conflict resolution and vector embeddings are read-only |

### Search, wide-column and graph

| Engine | What it reads | Script |
|---|---|---|
| Elasticsearch, OpenSearch, Open Distro | `_cluster/settings` (defaults, persistent, transient), `_nodes/settings`, `_cat/plugins` | Partial: `PUT _cluster/settings` with `persistent` (`null` resets); static and `index.*` settings go to a `yml` warning, plugins to a `bin/…-plugin` warning |
| Solr (standalone, SolrCloud) | System info, cluster status and properties, each collection's `/config` and overlay, modules, packages, cluster plugins | Partial: `CLUSTERPROP` / the cluster properties API, `POST /solr/<c>/config` set / unset, removing a cluster plugin; `solrconfig.xml` and `solr.in.sh` are warnings |
| Cassandra (4.0+) | `system_views.settings` / `system_properties`, keyspace replication and `durable_writes` | Partial: `ALTER KEYSPACE`; the server's goes in `cassandra.yaml` / `nodetool` warnings (those tables take no writes) |
| ScyllaDB | `system.config`, `system.versions`, keyspaces (tablets) | Yes: `ALTER KEYSPACE`, `UPDATE system.config` (live-updatable ones; in memory on that node until restart) |
| Amazon Keyspaces | Keyspaces, with a note | No: see below |
| Neo4j | `dbms.components`, `SHOW SETTINGS`, plugin versions, `SHOW DATABASES` (access, store, topology, options) | Partial: `CALL dbms.setConfigValue` (dynamic settings, Enterprise), `ALTER DATABASE` |
| Memgraph | Startup flags, runtime settings, storage info, query modules, license | Partial: `SET DATABASE SETTING`, storage mode, isolation level; startup flags and modules are warnings |
| Amazon Neptune | `/status`, with a note | No: see below |
| OrientDB | `GET /server` global properties (root user; else a note), database attributes | Partial: `ALTER DATABASE`; the global configuration goes in warnings |
| HelixDB | Mode, storage backend, memory limit and cache budget; the version is "API v2" | No: see below |

### Vector

| Engine | What it reads | Script |
|---|---|---|
| Qdrant | Version, telemetry (features, storage, HNSW, cluster), quotas | Partial: `PUT /quotas`; `config.yaml` and `QDRANT__` variables go in a warning |
| Milvus | The management port's (`9091`) `_cluster/configs` and info; the database's properties. Without the port, only the database's | Partial: the database's properties; the server's go to `milvus.yaml` / Helm warnings |
| LanceDB | Client version, edition by location, new-table options, storage options; each table's Lance configuration (`<table>/<key>`) | Partial: `ALTER TABLE … SET CONFIG` / `UNSET CONFIG`; connection options and a table's format are warnings |
| Chroma | Version, the pre-flight checks | No: see below |
| Weaviate | `/v1/meta` (version, edition, modules), `/v1/nodes` | No: see below |
| Ahnlich, Ahnlich AI | `INFOSERVER` (version, type, allocator size), the cluster's nodes | No: see below |

### Engines that can't

These engines don't report their configuration at all, or report it but have
no statement to change it. In the second case they appear above with the
*No* script.

| Engine | What is missing | Reason |
|---|---|---|
| Netezza | Reading | The configuration is the system registry (`nzsystem showRegistry`), and `SHOW SYSTEM DEFAULT` answers with notices, not rows. |
| InterSystems IRIS, Caché | Reading | The `.cpf` file is read with the `Config` classes of ObjectScript in `%SYS`, or the Management Portal. There are no SQL views. |
| Actian Zen | Reading | It's configured with Zen Control Center or `bcfg` (DTI), not SQL. |
| Mimer SQL | Reading | The `multidefs` file is changed with `mimcontrol`; no SQL reads it. |
| HeavyDB | Reading | `heavy.conf` and the `heavydb` options aren't readable through SQL. |
| Apache Ignite 3 | Reading | The cluster and node configuration (HOCON) is read with the CLI or the REST API, not SQL. |
| Ocient | Reading | It documents no SQL view of its configuration. |
| Access, dBase | Reading | They are files with no server: there's no server configuration. |
| NetSuite | Reading | SuiteAnalytics Connect is a read-only service that doesn't expose its configuration. |
| Generic ODBC | Reading | The engine is unknown, so DBine doesn't know its catalog. Use the engine's preset. |
| Pinecone | Reading | An API key can't read any server configuration: project settings are in the console and the Admin API. Indexes' settings are in [Compare schemas](#compare-schemas). |
| Faiss | Reading | It's a library over a file format, with no server. |
| Redshift | Script | The parameter group is AWS's API, not SQL. `SHOW ALL` is read. |
| H2 | Script | The database settings are fixed in the URL that opens it; the rest are the session's. |
| Denodo | Reading and script | VQL's `SET` writes the server's properties but nothing reads them back, so only the version is read. |
| Db2 for z/OS | Script | DSNZPARM is assembled into a module; no statement sets it. |
| MonetDB, SAP MaxDB, OpenEdge, Ingres, Apache Ignite 2 | Script | Their configuration is read from SQL, but it's changed in files or with their own tools. |
| Amazon DocumentDB, Amazon Keyspaces, Amazon Neptune | Script | The configuration is in the cluster parameter group, which only AWS's API shows and changes. |
| FerretDB | Script | It implements neither `setParameter` nor `profile`. |
| Couchbase | Script | Settings change only through REST (`POST /settings/…`, `POST /pools/default/buckets/{bucket}`) or `couchbase-cli`, and the editor speaks SQL++. |
| Chroma | Script | Its configuration is the server's YAML file and `CHROMA_…` variables; the API changes none. |
| Weaviate | Script | It's set with environment variables and a runtime overrides file; the API reads it back and changes nothing. |
| Ahnlich, Ahnlich AI | Script | Command-line options, read when it starts; the protocol changes none. |
| HelixDB | Script | Environment variables. |
| Phoenix, Apache Avatica | Script | HBase's configuration is `hbase-site.xml` on every server (a few properties reload with the HBase shell's `update_config`), and Phoenix's client properties go in the client's `hbase-site.xml`. Avatica reports only JDBC metadata. |
| Power BI | Script | The capacity changes in Azure or the Fabric admin portal; the model through the service or its REST API. |

### Tested against real servers

PostgreSQL 16, TimescaleDB, YugabyteDB, CockroachDB 26.3, RisingWave 3.1,
Materialize, CrateDB 6.4, H2 2.1, Cloud Spanner (emulator), Aurora DSQL (with
PostgreSQL 16 as a stand-in), SQL Server 2022 and 2025, Babelfish, MySQL 8.4
and 9.7, MariaDB 11.8, TiDB 8.5, StarRocks 4.1, Doris 4.1, Manticore 29.9,
GreptimeDB 1.2, Oracle 23 Free, Firebird 5, Db2 LUW 12.1, ClickHouse 26.9 and
22.8, Timeplus Proton 3.0, Trino 483, Presto, Dremio 26, Drill 1.22, BigQuery
(emulator, datasets only), DuckDB and SQLite (in process), libSQL (sqld
0.24), Flight SQL (GizmoSQL, and InfluxDB 3 over DataFusion), Phoenix 5.0 with
Avatica, TDengine 3.3 and 3.4, IoTDB 1.3 and 2.0, InfluxDB 1.8, 2.9 and 3.11,
ksqlDB 7.7, MongoDB 7 (standalone and replica set), FerretDB 2.7, Redis 7.4
and 8.10, Valkey 9.1, Dragonfly 2.0, etcd 3.5, CouchDB 3.5, Couchbase CE 8.0,
DynamoDB Local, Cosmos DB (emulator), Elasticsearch 8.15, OpenSearch 2.17,
Open Distro 7.10, Solr 9.10 (standalone and cloud), Cassandra 5.0, ScyllaDB
2026.3, Neo4j 5.26 (Community and Enterprise), Memgraph 3.13, OrientDB 3.2,
HelixDB 0.0.19, Qdrant 1.20, Chroma 1.4, Milvus 2.6, Weaviate 1.41, LanceDB
(local folder), Ahnlich 0.3, Ahnlich AI 0.4 and Pinecone Local (the "can't"
above).

Unit tests only (the reads and the scripts follow the vendor's documentation;
no server was available): Azure SQL Database and Managed Instance, Fabric,
Synapse, Aurora and Cloud SQL (both engines), AlloyDB, KingbaseES, openGauss,
Greenplum, Cloudberry, Greengage, EDB, Fujitsu, Yellowbrick, Redshift, Denodo,
OceanBase, SingleStore, Databend, VeloDB, SAP HANA, Snowflake, Databricks,
Athena, Power BI, Amazon DocumentDB, KeyDB, Redis Stack, Amazon Keyspaces,
Amazon Neptune, kdb+ (its test container doesn't start), Dremio over Flight
SQL, TimechoDB, and every ODBC preset except Db2 LUW.

## ER diagram editing

**Edit** on the ER diagram ([er-diagram.md](er-diagram.md#editing)) edits
the database through the engine's table designer and applies the changes
with the same script as **Compare schemas** (`Driver::sync_script`). So it
is offered wherever the driver has a designer (`Driver::designer`) whose kind
the engine syncs (`Driver::supports_schema_sync_for`), and only on cards of
that kind; relations are drawn where the designer has foreign keys
(`DesignerSpec::foreign_keys`). On a read-only connection the button is
there, disabled. Saved diagrams, notes and the rest of the viewing work on
every engine.

| Engines | What's missing | Why |
|---|---|---|
| Amazon Neptune, Apache Calcite Avatica, Apache Drill, Arrow Flight SQL, CouchDB, Denodo, InfluxDB 1 (InfluxQL), InfluxDB 2 (Flux), InfluxDB 3 (SQL), Oracle NetSuite (SuiteAnalytics Connect), Power BI | **Edit** (the diagram is read-only) | No table designer: graphs and measurements have no declared schema, Drill, Flight SQL and Avatica query other sources, Denodo's views are defined in Denodo, NetSuite and Power BI are read-only, and CouchDB's databases have no columns. |
| Redis, Valkey, Dragonfly, etcd | **Edit** | Their designer creates keys, which have no schema to change (Redis, Valkey and Dragonfly sync their search indexes, which aren't tables). |
| Neo4j, Memgraph | editing the cards | The designer creates indexes; the diagram draws labels and relationship types, whose properties aren't declared. **Edit** only adds indexes. |
| Ahnlich, Ahnlich AI, Amazon Athena, Amazon Aurora DSQL, Amazon DocumentDB, Amazon DynamoDB, Amazon Keyspaces, Apache Cassandra, Apache Cloudberry, Apache Doris, Apache Hive, Apache Ignite 2, Apache Ignite 3, Apache Impala, Apache IoTDB, Apache Kyuubi, Apache Phoenix, Apache Solr, Archivos dBase (DBF), Azure Cosmos DB, Chroma, ClickHouse, Cloudera CDP (Hive por HTTP), Couchbase, CrateDB, Databend, Dremio, Elasticsearch, Faiss, FerretDB, Greengage DB, Greenplum, GreptimeDB, HeavyDB (OmniSciDB), HelixDB, KDB+, ksqlDB, LanceDB, Machbase, Manticore Search, Materialize, Milvus, MongoDB, Ocient, Open Distro for Elasticsearch, OpenSearch, Pinecone, Presto, Qdrant, RisingWave, ScyllaDB, SingleStore, Spark Thrift Server, SQream DB, Starburst, StarRocks, TDengine, TimechoDB, Timeplus Proton, Trino, VeloDB, Weaviate | drawing relations | The engine has no foreign keys, or doesn't keep them as constraints (Greenplum and its forks accept `REFERENCES` but drop it), so the designer doesn't create them. Tables, columns and deletes are edited as everywhere else. |

The ODBC presets share one driver: **Edit** is offered on all of them, and
a preset whose engine can't apply a change (Db2 for z/OS and nullability, for
example) fails at **Run** with the engine's message, as the designer does.

What each engine can change in a table (types, keys, indexes) is the
designer's and the sync's: see the tables in [Compare schemas](#compare-schemas).

**Tested against real servers:** PostgreSQL 16, MySQL 8.4 and SQL Server 2022
(`src-tauri/src/commands/diagram_tests.rs`, `dbine-test-postgres`,
`dbine-test-mysql`, `dbine-test-sqlserver`). One script, in the order the
diagram sends it, creates two tables (one with a relation to an existing
table) and changes an existing one: a new column with a relation to a table
created in the same script, a relation with ON DELETE CASCADE, and a dropped
column. A fresh read of the database finds all of it. Names with `'`, `"`,
`\` and `;` come out quoted on PostgreSQL, MySQL, SQL Server and SQLite.

## Key search in the explorer

In key-value engines, a database can have millions of keys. DBine does not
list them all: the **Keys** node searches on the server, one page at a time.
The contract is in `crates/dbine-driver/src/keys.rs` (`Driver::key_search` and
`Session::scan_keys`).

- **Search box** in the first row of **Keys**. Enter searches on the server
  and Esc shows everything again. It saves each connection's latest searches.
- **Pages** of 500 keys with **Load more**. The node shows how many there are
  in total. A very selective search keeps requesting pages by itself for a few
  seconds, so as not to start with an empty list.
- **Namespace folders** according to the engine's separator (`user:1:cart`
  ends up in `user › user:1`). A prefix with a single key shows the key
  without a folder. Right click on a folder › **Search on the server** shows
  all the keys of that prefix, not only the loaded ones.
- **Type and TTL** of each key, when the engine has them.

| Engine | Search | Separator | Type filter | TTL |
|---|---|---|---|---|
| Redis, Valkey, Dragonfly | `SCAN … MATCH` with wildcards (`*`, `?`, `[…]`); text without wildcards = the keys that contain it, with the exact key first. Case-sensitive. | `:` | On the server with `SCAN … TYPE` (Redis 6 or later); in earlier versions DBine filters | `PTTL` |
| etcd | Prefix, inside the connection's prefix; pages follow the key order | `/` | It has no types | The key's lease |

The total comes from `DBSIZE` in Redis and from the range's `count` in etcd.
Each Redis page checks at most 50,000 keys and returns what it found, so a
search over millions of keys does not block the session.

### Engines without key search

- **DynamoDB:** the explorer lists tables, not items. Items are seen with
  "View data" and filtered with the per-column filters.
- **All other engines:** their objects are tables, collections or indexes,
  which are listed in full and filtered with the explorer's "Filter" box.

### Tested against real servers

`key_search` in `crates/drivers/redis/tests/integration.rs` (Redis 7, Valkey,
Dragonfly) and in `crates/drivers/etcd/tests/integration.rs` (etcd 3.5):
pagination with total and cursor, wildcards, text without wildcards, type
filter and TTL.

## Bulk load

Engines without their own bulk load (`bulk_load`), or with a partial one.
The migration uses generic batched insertion there.

| Engine | What is missing | Reason |
|---|---|---|
| Amazon Neptune | Bulk load | openCypher over HTTPS treats each request as its own transaction and there are no multi-request transactions: a cancelled load with a request in flight would commit it anyway, after finishing. Generic insertion has the same limit. Neptune's bulk loader reads from S3 and needs an IAM role, outside what a connection sees. |
| Neo4j, Memgraph | Loading relationships | The load creates nodes (`UNWIND … CREATE`); a relationship needs its source and target nodes. |
| Neo4j, Memgraph | Leap seconds (`:60`) | Cypher's temporal values do not have them: the load rejects them. |
| Memgraph | Dates outside years 0 to 9999, byte arrays | Memgraph does not store them (the load rejects them); bytes go as `0x…` text. |
| Flight SQL: GizmoSQL (DuckDB) | Loading only some columns of a table when they include `STRUCT`, `LIST`, `MAP` or `UNION` | That load uses a prepared `INSERT`, and GizmoSQL does not accept nested values as parameters (the load rejects it). Loading all the columns uses bulk ingest (`CommandStatementIngest`), which does accept them. |
| Flight SQL: GizmoSQL (DuckDB) | Loading only some columns when a `HUGEINT` has more than 38 digits | GizmoSQL passes each parameter of the prepared `INSERT` through its text, and there a 39-digit `HUGEINT` fails (the load rejects it). Loading all the columns has no limit. |
| Flight SQL: GizmoSQL (DuckDB) | `UHUGEINT`, `BIT`, `BIGNUM` or `TIMETZ` inside a nested type (such as `UHUGEINT[]` or `STRUCT(a BIT)`), on read and on load | Over Arrow they arrive as the raw bits of a `DECIMAL(38,0)`, DuckDB's internal bytes or a time without its zone. On their own they are read and loaded as text, converted on the server; inside a nested type there is no way to do it, and they are rejected. |
| Flight SQL without transactions | Rolling back a commit window that fails | Each batch (or each round of the prepared `INSERT`) is committed separately: what was already committed stays, and the error says so. |
| Power BI | Bulk load, native copy | A model has no row API for imported models (only deprecated push datasets take rows through REST, which DBine doesn't support), so a model is a source of a migration and never a target. |

## Bulk transfer (migrating data)

How the migration moves data (`docs/bulk-transfer.md`) in each engine. All
engines read and load through the transfer engine; what changes is the path:

- **Bulk load:** the engine's own load path (`bulk_load`). Without it, the
  migration writes batched `INSERT`s (`insert_script`).
- **Direct copy:** between two databases of the same engine, rows do not go
  through the app (`copy_native`).
- **Typed read:** cells come out with their exact type (decimals with all
  their digits, complete binaries, dates with their precision), not as the
  grid's text. Unless stated otherwise, all engines in the list have it.
- **Faithful clone** and **syncing only what changed** only exist between
  databases of the same engine.

Tested against real servers (`dbine-test-*` containers): all those listed
without a mark. What says "not tested live" has no container or emulator and
follows the vendor's documentation; it is below, in the limitations.

| Engine | Bulk load | Direct copy | Faithful clone | Sync |
|---|---|---|---|---|
| PostgreSQL, TimescaleDB, KingbaseES, AlloyDB, Cloud SQL, Aurora, EDB, Fujitsu | binary `COPY … FROM STDIN` (text if a column has no encoder: arrays, `interval`, `money`, enums) | yes (a `COPY TO` → `COPY FROM`, only with the same native types) | yes | yes |
| YugabyteDB | binary `COPY` | yes | no | yes |
| openGauss | binary `COPY` | yes | no | no |
| Greenplum, Cloudberry, Greengage | text `COPY FROM` | no | no | no |
| CockroachDB, Redshift, CrateDB, H2, Denodo, RisingWave, Yellowbrick, Materialize | none (batched `INSERT`) | no | no | no |
| SQL Server, Azure SQL | `INSERT BULK` with `TABLOCK` and 32,767-byte TDS packets | yes (rows as TDS bytes, not decoded) | yes | yes |
| Fabric, Babelfish | none (batched `INSERT`) | no | no | no |
| MySQL, MariaDB, Aurora MySQL, Cloud SQL MySQL | `LOAD DATA LOCAL INFILE` from memory (multi-row prepared `INSERT` if the server has `local_infile` off) | no | no | no |
| TiDB | multi-row prepared `INSERT` | no | no | no |
| OceanBase, SingleStore | `LOAD DATA LOCAL` (not tested live) | no | no | no |
| StarRocks, Doris, VeloDB, Databend, GreptimeDB | multi-row `INSERT … VALUES` | no | no | no |
| Manticore | none (`insert_script`) | no | no | no |
| Oracle, Oracle Autonomous | array DML (`INSERT` with batch binds) | yes (with time zone regions and extended JSON) | no | no |
| SQLite | prepared `INSERT` in one transaction per window | yes (read-only `ATTACH` + `INSERT … SELECT` by `rowid` ranges) | no | no |
| DuckDB | Appender | yes, only within the same instance | no | no |
| libSQL / Turso | multi-row prepared `INSERT` over HTTP | no | no | no |
| ClickHouse, Timeplus | `INSERT … FORMAT RowBinary` | yes (RowBinary from one to the other) | no | no |
| Firebird | `EXECUTE BLOCK` with many `INSERT`s | no | no | no |
| SAP HANA | batched prepared `INSERT` (not tested live) | no | no | no |
| Db2, Sybase, SQL Anywhere, Informix, Teradata, Vertica, Access, dBase and generic ODBC | prepared `INSERT` with parameter arrays | no | no | no |
| Hive, Impala, Spark, Kyuubi, Cloudera (ODBC) | none (multi-row `INSERT`) | no | no | no |
| NetSuite | read-only | — | — | — |
| Flight SQL (GizmoSQL…) | `CommandStatementIngest` (or prepared `INSERT`) | no | no | no |
| Phoenix, Avatica | batched `UPSERT` / prepared `INSERT` | no | no | no |
| Aurora DSQL | multi-row `INSERT`, windows of up to 3,000 rows over several connections (not tested live against real DSQL) | no | no | no |
| Snowflake | `INSERT … SELECT` from a work table (not tested live) | no | no | no |
| BigQuery | load jobs from line-delimited JSON | no | no | no |
| Databricks | `INSERT … VALUES` per window (not tested live) | no | no | no |
| Athena | `INSERT … VALUES`, Iceberg tables only (not tested live) | no | no | no |
| Trino, Presto, Starburst | `INSERT … VALUES` (one transaction per statement) | no | no | no |
| Dremio | `INSERT … SELECT CAST … FROM (VALUES …)`, only tables with DML (Iceberg) | no | no | no |
| Drill | none: read-only | — | — | — |
| Cloud Spanner | `insert` mutations | no | no | no |
| Cassandra, ScyllaDB | prepared `INSERT`, 256 in flight | no | no | no |
| Amazon Keyspaces | same as Cassandra (not tested live) | no | no | no |
| MongoDB, FerretDB, DocumentDB | unordered `insertMany` | yes, among the three (raw BSON) | no | no |
| Cosmos DB (NoSQL) | transactional batches by partition key | yes, between Cosmos DB | no | no |
| Couchbase | SQL++ `INSERT` with parameters | no | no | no |
| CouchDB | `_bulk_docs` | no | no | no |
| DynamoDB | `TransactWriteItems` with conditional puts | no | no | no |
| Elasticsearch, OpenSearch, Open Distro | `_bulk` NDJSON (Open Distro not tested live) | no | no | no |
| Solr | `/update` with JSON | no | no | no |
| Qdrant | batched upserts by point id, with `wait=true` (no transactions) | no | no | yes, by rows: hash buckets of the point id |
| Chroma | batched upserts by record id (never over the server's largest batch) | no | no | yes, by rows: hash buckets of the record id |
| Pinecone | batched upserts by record id (1,000 records or 1.8 MB per request; 96 records when the index embeds text), in the four modes; no transactions | no | no | yes, by rows: hash buckets of the record id |
| LanceDB | `add` in Arrow batches of the table's own types, one commit (one version) every `commit_rows` rows | no | no | yes, by rows: hash buckets of the key |
| Faiss | one write of the index file, after training an untrained index on the incoming rows | yes, Faiss to Faiss: the file and its sidecar byte for byte | yes: each index created with its own factory string, then copied whole | yes, by rows |
| Milvus | batched inserts by primary key (no transactions) | no | no | yes, by rows: hash buckets of the primary key |
| Ahnlich | batched `SET`s (512 entries or 4 MB per command; the server takes 10 MB per request by default), no transactions | no | no | yes, by rows: hash buckets of the vector's float32 bits |
| Ahnlich AI | batched `SET`s of the raw inputs (512 per command), which the store's model embeds, no transactions | no | no | yes, by rows: hash buckets of the input (needs `STOREORIGINAL`) |
| Weaviate | `POST /v1/batch/objects` by object id (no transactions) | no | no | yes, by rows: hash buckets of the object id |
| Redis, Valkey, Dragonfly | `HSET` in `MULTI`/`EXEC` | no | no | no |
| etcd | put transactions | no | no | no |
| HelixDB | `add_n` / `add_e` requests of up to 500 rows or 1.5 MB, each one a transaction; the server numbers new elements, so `$id` isn't loaded | no | no | yes, by rows: hash buckets of a key of properties (`$id` doesn't survive a copy) |
| Neo4j, Memgraph | `UNWIND $rows CREATE (n:Label) SET n += r` | no | no | no |
| Amazon Neptune | none (see "Bulk load") | no | no | no |
| OrientDB | `BEGIN; …; COMMIT;` scripts through `/batch` | no | no | no |
| InfluxDB 1, 2 and 3 | line protocol | no | no | no |
| TDengine | multi-row `INSERT` | no | no | no |
| IoTDB, TimechoDB | `insertTablet` in columns | no | no | no |
| ksqlDB | `/inserts-stream` row by row | no | no | no |
| KDB+ | one typed columnar table per IPC message (up to 50,000 rows), appended by `insert` (`upsert` on a keyed table) | no | no | no |

### Graph labels as migration sources

HelixDB, Neo4j, Memgraph and Amazon Neptune can be the source of a migration:
each label is read as a table ([migration.md](migration.md#graph-labels-as-sources)).

| Engine | What is listed | Ids |
|---|---|---|
| HelixDB | node labels and edge labels | `$id`, and `$from` and `$to` on edges, as the server numbers them; foreign keys for an edge label that joins one node label |
| Neo4j, Memgraph, Amazon Neptune | node labels and relationship types | `$id` (`elementId` in Neo4j 5; `id` as text in Neo4j 4, Memgraph and Neptune) and `$from` and `$to` on relationships, as text; no foreign keys |

OrientDB's `edge` and Power BI's `relationship` aren't listed: they aren't
labels of this kind.

**Tested against real servers:** HelixDB (v0.0.19, to pgvector and back), Neo4j
and Memgraph (to PostgreSQL). **Untested:** Amazon Neptune, which runs the same
code as Memgraph (its `startNode` and `endNode` have not been checked against a
server), and the sync of HelixDB to HelixDB. A node label and an edge label with
the same name in HelixDB go to one target table, which can clash.

### Speed

Orders of magnitude measured in local containers (a single machine, source
and target on the same network): they are for comparing paths, they promise
nothing in another environment or against a remote server.

- **Millions of rows per second:** SQLite and DuckDB (read and load), Flight
  SQL (against DuckDB) and the direct copy of DuckDB, ClickHouse and
  PostgreSQL.
- **Hundreds of thousands:** PostgreSQL, SQL Server, MySQL and MariaDB,
  ClickHouse, MongoDB, Redis and compatibles, Oracle, TiDB (read) and
  InfluxDB.
- **Tens of thousands:** Cassandra, ScyllaDB, TiDB (load), Firebird, Neo4j,
  Memgraph, Elasticsearch, OpenSearch, CouchDB, Couchbase, etcd, TDengine,
  IoTDB, libSQL and Dremio's read.
- **Thousands:** DynamoDB, Phoenix, ksqlDB, StarRocks, Dremio (load, limited
  by its planner) and Cosmos DB against its emulator (1,000 to 6,000).
- On SQL Server the 700,000 rows/s mark could not be measured: the available
  container is emulated `amd64` on an `arm64` Mac and the limit is the
  server. It gave 200,000 to 270,000 rows/s with direct copy.

### Limitations and rejections

A rejection is a failure with a cause, before or during the load: the
migration does not change the data silently nor leave it half done without
saying so.

**Relational**

- **PostgreSQL and derivatives.** Direct copy only works with the same native
  types on both sides and without columns tied to their server (`money`,
  `oid`, `reg*`); otherwise it is read and loaded. CockroachDB does not load
  through `COPY` (its extended protocol does not support it), and Redshift,
  CrateDB, H2, Denodo, RisingWave and Yellowbrick have no binary `COPY FROM
  STDIN` (Redshift only from S3): they write `INSERT`s. Materialize could load
  through text `COPY`; it stays pending because there is no container to
  verify it. Redshift, Denodo, H2, CrateDB, the streaming engines and
  Yellowbrick read through the simple protocol: everything arrives as the
  server's text. A target failure (a constraint, a full disk) only shows up
  when its window ends; with commit set to 0 the whole table is one window.
- **PostgreSQL with "Simple protocol only".** A connection that uses only the
  simple protocol (a gateway that rejects the extended one; see
  [script execution](script-execution.md#query-protocol-postgresql)) does not
  copy, does not compare data and does not clone: those operations need the
  extended protocol and are rejected with the reason.
- **Cloning and sync in PostgreSQL.** YugabyteDB does not clone (tablets and
  hash partitioning are not in PostgreSQL's catalog); openGauss has a
  PostgreSQL 9.2 catalog with its own storage options and does not sync
  either (it has no `hashtextextended`); Greenplum and derivatives have
  distribution policies, do not load binary `COPY` into temporary tables and
  their version 6 has no `hashtextextended`; CockroachDB has no `COPY FROM`
  over the extended protocol. Sync requires PostgreSQL 11 or later. With
  PostgreSQL 15 and 16 it uses `UPDATE` plus `INSERT` (its `MERGE` does not
  return the action); from 17, a single `MERGE`. Triggers and foreign keys
  are turned off while applying with `session_replication_role = replica`; if
  the role cannot, they fire and the log says so.
- **SQL Server.** `sql_variant` is rejected (it cannot be declared in
  `INSERT BULK` or passed as bytes). Fabric and Babelfish have no bulk load
  or direct copy (`INSERT BULK` could not be verified) and do not clone:
  Fabric has no *filegroups*, partitions, triggers or temporary or in-memory
  tables, and Babelfish's `sys` catalog is a partial emulation.
  `DBINE_SQLSERVER_NO_RAW=1` forces the decoded path instead of the
  raw-bytes copy.
- **Sync in SQL Server.** The key columns have to be `NOT NULL` on both
  sides (a null key falls in no group and does not match in the `MERGE`): it
  is rejected with the reason. An identity column that is not the first in
  the key, or with a negative increment, cannot follow the source and is
  rejected. If the key *collations* differ, all rows from both sides are
  applied; if the target considers two source keys equal, it is rejected.
- **MySQL and family.** `LOAD DATA LOCAL` turns invalid values and duplicate
  keys into warnings: a window with warnings, or with fewer rows than were
  sent, is rolled back and fails. TiDB does not use `LOAD DATA` because it
  commits by itself, even with `autocommit` off, and a failed window could
  not be rolled back. Bytes into a text column have to be valid UTF-8. Unique
  and foreign keys stay active. Table locking only exists in MySQL and
  MariaDB. StarRocks, Doris and VeloDB could load faster with Stream Load,
  but that is HTTP on other ports and the driver has no HTTP client;
  Manticore has no `LOAD DATA` or NULL. OceanBase, SingleStore, Doris,
  VeloDB and Databend, not tested live (no container); GreptimeDB, round trip
  only. Geometry is MySQL's internal value (SRID + WKB).
- **Oracle.** An empty `VARCHAR2`, `CHAR` or `RAW` is rejected, because Oracle
  stores it as NULL. A `GENERATED ALWAYS` identity with "preserve identity" is
  rejected and the message states the `ALTER … MODIFY … GENERATED BY DEFAULT`
  that is needed: DBine never modifies the table. With table locking
  (`APPEND_VALUES`) tables with LOB or JSON load through the normal path
  (ORA-65501). Values over 32 KB go one row at a time. Oracle Autonomous, not
  tested live.
- **SQLite and libSQL.** SQLite rejects `NaN` (it would store it as NULL).
  Direct copy does not accept an in-memory database as the source. When
  copying in batches within the same file, the open read prevents the default
  journal mode from committing: the load fails saying WAL mode avoids it. A
  table without `rowid` (view, `WITHOUT ROWID`) is copied with a single
  statement, and if it takes longer than the file can stay locked, it is
  interrupted and falls back to batches. libSQL has no direct copy (they are
  two servers that cannot see each other) and `sqld` cuts a value or row at
  5,000,000 bytes.
- **DuckDB.** Direct copy only works within the same instance (same file or
  `:memory:`): two different files are two instances and attaching one that is
  open by another is not safe. `TIMESTAMPTZ`, `INTERVAL`, enums and `JSON`
  into `MAP` go through a temporary table and a conversion in SQL, because of
  the Appender's limits.
- **ClickHouse.** `Dynamic` and `Variant` are not read (their text loses the
  subtype and the NULL); `JSON` and `AggregateFunction` are read as text.
  Direct copy is not valid with `AggregateFunction`. A `DateTime` is emitted
  in UTC: the zone name does not travel. When loading into `Date` the time is
  lost, in `DateTime` the fractional seconds, and in `DateTime64(n)` the
  digits beyond `n`: rejecting them when the lost part is not zero is still
  pending.
- **Firebird.** There is no Firebird 4 batch API in the pure Rust client; the
  `INSERT`s go in `EXECUTE BLOCK` of up to 800 rows, and tables with BLOB one
  row at a time. A `TIMESTAMP WITH TIME ZONE` with a region is read as the
  server's text. No direct copy.
- **SAP HANA.** Not tested live. A value that the parameter does not store as
  is gets rejected: decimals beyond precision or scale, out-of-range `REAL`,
  `NaN` and infinity, fractions of a second that do not fit, nonexistent
  dates and times, text that is not UTF-8 and GeoJSON. A session with
  autocommit off is rejected (its open work would be committed or lost). A
  `GENERATED ALWAYS` identity with "preserve identity" stops the load.
- **ODBC (Db2, Sybase, SQL Anywhere, Informix, Teradata, Vertica, Access,
  dBase…).** Reading fails instead of truncating; table locking is ignored;
  "preserve identity" turns on `IDENTITY_INSERT` only in Sybase and in SQL
  Server over ODBC (Db2 `GENERATED ALWAYS` rejects the value). Only the
  generic preset against SQL Server (ODBC 18) was tested live; the row-by-row
  path of drivers without parameter arrays was not tested. Hive, Impala,
  Spark, Kyuubi and Cloudera read row by row (their drivers report the length
  of `STRING` wrongly) and have no bulk load: each `INSERT` is a job that
  writes a file, and the real path (files to HDFS or S3 and `LOAD DATA`) is
  not reachable over ODBC. NetSuite is read-only.
- **Flight SQL.** A DuckDB `INTERVAL` goes as text, inside a nested type it is
  rejected, and the maximum cannot round-trip. With no transactions on the
  server, each batch commits by itself (see "Bulk load"). GizmoSQL without
  ingest loads row by row (~1,500 rows/s).
- **Phoenix and Avatica.** Times and timestamps cross the protocol in
  milliseconds: a finer fraction makes the load fail. `FLOAT` travels as
  `DOUBLE`, and arrays cannot be parameters in JSON serialization. The load
  never overwrites an existing row: a repeated key fails when counting at the
  end. The size bound of each read is measured just before; a concurrent
  writer can enlarge a frame. Avatica's JSON serialization has unit tests
  only.
- **Aurora DSQL.** Not tested live against real DSQL (it was tested with
  PostgreSQL as a stand-in). DSQL cuts every transaction at 5 minutes and
  limits each to 3,000 rows and 10 MiB, indexes included: that is why it does
  not use `COPY` and each window is its own `INSERT`. Reading by key pages
  uses separate snapshots: rows that change during the copy can look old or
  new. Without a primary key, the table is read in a single statement.

**Cloud and analytical engines**

- **Snowflake.** Not tested live. The SQL API rejects `PUT` and `GET`, so
  there is no staged load with files: it inserts into a transient work table
  next to the target and at the end a single atomic `INSERT … SELECT` runs. A
  `VARIANT` value with `undefined`, `NaN` or `Infinity` is rejected.
- **BigQuery.** The load uses load jobs (free, atomic); the quota is 1,500
  per table per day, that is 150 million rows per table and day with windows
  of 100,000. Reading a base table costs nothing; a view, an external table
  or a read with a filter runs a query that is billed. Bytes that are not
  UTF-8 into `STRING` and text that is not JSON into `JSON`/`STRUCT`/`ARRAY`
  are rejected. There is no table locking or identity.
- **Databricks.** Not tested live. Load through `INSERT` into Delta tables; if
  it fails after a commit, the table goes back to the previous version with
  `RESTORE TABLE`, only when the later versions are exactly those of this
  load. Loading through `COPY INTO` from a volume would need a volume that the
  connection does not configure.
- **Athena.** Not tested live. Only Iceberg tables load (an `INSERT` is an
  atomic commit); a Hive table can leave files written in S3 with no way to
  undo them, and views, Delta Lake and Hudi are read-only: all are rejected
  up front with the reason. Nested columns with `VARBINARY` are rejected in
  both directions.
- **Trino, Presto and Starburst.** There is no bulk load API. A decimal with
  more decimals than the column, a time with more fraction than the
  precision, or a timestamp with time into `DATE` are rejected instead of
  rounded. The Iceberg and Delta Lake connectors receive one statement at a
  time (concurrent commits collide).
- **Dremio.** It only loads into tables that accept DML (Iceberg). `STRUCT`,
  `LIST` and `MAP` columns are not loaded. One statement at a time; the load
  is limited by the planner (~2,000 rows/s).
- **Cloud Spanner.** Writes never overwrite rows (`insert`); a commit that
  Spanner rejects for size is split in half. Tested against the emulator.
- **Drill.** Read-only: it has no `INSERT`, only `CREATE TABLE AS SELECT` from
  what Drill itself reads.

**Documents, key-value, search, graphs and time series**

- **Cassandra, ScyllaDB, Keyspaces.** Tables with counters do not load
  (counters do not accept `INSERT`). A value finer than a millisecond in a
  `timestamp` is rejected, and schema conversion still reports it as a loss
  of precision instead of an error: aligning them is pending. A `datetime`
  into a `time` column drops the date silently: rejecting it is pending.
  Without transactions: the commit only sets the pace of progress, and a
  cancelled load can let what it had in flight land. Amazon Keyspaces, not
  tested live.
- **MongoDB, FerretDB, DocumentDB.** Dates have millisecond precision (a finer
  fraction is cut); `Decimal128` stores 34 digits (a longer one fails). A NULL
  field is omitted. Row by row between collections, a column that mixes
  `objectId` and `string`, or `int` and `long`, is rejected because values
  are not told apart one by one; direct copy (raw BSON) has no such limit. A
  document with a repeated field or with `$` keys that Extended JSON would
  read as another type fails on read, with its `_id`. DocumentDB, not tested
  live.
- **Cosmos DB.** Tested only against the emulator (about 1,000 to 2,000
  rows/s of load and 6,000 of read). Items without `id` do not load, an
  existing `id` fails the load, an item over 2 MB is rejected, and a failed
  batch leaves nothing. A lost response (408, 5xx) may have been applied: the
  error says so. An explicit `null` and a missing field are both NULL when
  moving to another engine; between Cosmos DB and Cosmos DB direct copy moves
  the items and tells them apart. Row-level sync from Cosmos to Cosmos does
  not exist.
- **DynamoDB.** An item over 400 KB, a number with more than 38 digits or
  outside 1E-130..9.99E+125 is rejected before sending. The load never
  replaces: an existing or repeated key cancels the transaction and the load
  fails. It does not load into indexes. With no columns requested, a first
  pass reads everything to learn the attributes (it reads twice).
- **Couchbase.** The load goes through SQL++ (the driver only speaks REST, no
  KV); an existing key fails the load. A document that is not a JSON object
  fails the read. A whole float (`1.0`) comes back as an integer.
- **CouchDB.** Design documents are skipped; `_id` is always text; a conflict
  (existing `_id`) fails the load.
- **Elasticsearch, OpenSearch, Open Distro.** A nested field that is moved to
  a dotted key (`metrics.mem`) loses nothing but changes shape. Fields that
  the mapping does not list and dotted keys travel together in the `_source`
  column; with no columns requested, the rest come from the mapping. Open
  Distro, not tested live (no container).
- **Solr.** Insert only (`_version_: -1`). It rejects fields the schema does
  not define, values that do not fit exactly (Solr truncates fractions and
  overflows integers without warning), empty or null-containing lists, and a
  `copyField` target whose value is not the one Solr would copy.
- **Qdrant.** No transactions, so a transfer or a sync isn't atomic: what was
  written before a failure stays, and the error says how many points were
  written. Reads are typed scrolls; a payload key that shows up only while
  copying fails the read (the collection changed meanwhile). **Insert** fails
  if a point with that id exists (use Update or Upsert); a row without an `id`
  gets a new UUID, so retrying such a load duplicates the points. The key of a
  write is always `id`: Qdrant only addresses points by it. The read filter
  has to be a Qdrant filter in JSON. `copy_native` and `clone_script` are not
  implemented, as in CouchDB, Elasticsearch and Solr, so the migration's Clone
  mode isn't offered; "Clone table…" works through the generic path.
- **Chroma.** No transactions, so a transfer or a sync isn't atomic: what was
  loaded before a failure stays. A read pages the collection with `get` by
  `limit` and `offset` (Chroma has no cursor) and asks only for the fields
  the columns need; without asked-for columns, a first pass gathers every
  metadata key and whether any record has a uri. A missing key is a NULL
  cell: Chroma keeps no null in metadata. The read filter is Chroma's own, as
  JSON: `{"where": …, "where_document": …, "ids": […]}`, or a `where` alone.
  **Insert** adds after checking that none of the batch's ids exists (Chroma's
  `add` would skip them without a word), **Update** changes the given fields
  of the records that exist (a null metadata value removes the key; a null
  document, uri or embedding leaves it as it was, because Chroma can't
  remove those), **Upsert** does both and **Replace** deletes every record
  and loads. The key of a write is always `id`. A row without an `id` gets a
  new UUID, so retrying such a load duplicates the records, and every row
  needs its embedding. `copy_native` and `clone_script` are not implemented,
  so the migration's Clone mode isn't offered; "Clone table…" works through
  the generic path (checked live on 1.4.4: the copy came out with the same
  records, embeddings and index).
- **Pinecone.** No transactions, so a transfer or a sync isn't atomic: what was
  written before a failure stays. A serverless index is eventually consistent:
  a read right after a write may not see it. A transfer lists the ids (100 per
  page on serverless and BYOC indexes) and fetches the records; a pod index
  can't list ids, so it is read by query, up to 10,000 records, and a note says
  it isn't every record. A record without an id gets a new UUID, so retrying
  such a load duplicates the records. The key of a write is always the id.
  `copy_native` and `clone_script` are not implemented, so the migration's
  Clone mode isn't offered; "Clone table…" works through the generic path, on
  vector and document indexes.
- **LanceDB.** Every write is one atomic commit, a new version of the table: Insert, Update and Upsert (`merge_insert`) commit their rows together, a bulk load commits every `commit_rows` rows, and a notebook's write gathers its rows and commits once, so a failure leaves the table as it was. **Replace** deletes and then adds: two versions, and it says it isn't atomic. Reads are LanceDB's scan with the read's filter as a SQL filter. `copy_native` and `clone_script` are not implemented, so the migration's Clone mode isn't offered and "Clone table…" goes through the generic path; `CREATE TABLE … CLONE` in the console makes a shallow clone (see [Backups](#backups)).
- **Faiss.** A load writes the index file once, atomically, so a failure leaves the index as it was. An untrained index is trained first on the incoming rows. Without an IDMap or an IVF the ids are positions, so a removal renumbers the ones after it.
- **Milvus.** No transactions, so a transfer or a sync isn't atomic: what was
  loaded before a failure stays. Reads page through the collection by primary
  key (the collection has to be loaded) and hand over every field and every
  key of the dynamic field; a key that shows up only during the copy fails the
  read (the collection changed meanwhile). A function's output, such as
  BM25's sparse vector, can't be read and is left out. **Insert** checks that
  none of the batch's keys exists first; an `autoID` key is left for Milvus to
  make unless the load keeps the source's: then `allow_insert_auto_id` is on
  only while writing (`collections/alter_properties`, and
  `drop_properties` after, unless the collection had it) and the write says so
  in a note. A `VarChar` is measured in bytes: a value too long in bytes is
  refused before the batch, with the column, its bytes and the limit. A date
  goes into a `Timestamptz` as its midnight UTC, and geometry as WKT without
  the SRID. The key of a write is always the
  primary key. The read filter has to be a Milvus boolean expression.
  `copy_native` and `clone_script` are not implemented, so the migration's
  Clone mode isn't offered; "Clone table…" works through the generic path.
- **Ahnlich.** No transactions, so a transfer or a sync isn't atomic: what was
  loaded before a failure stays. The read pages the store with its cursor; with no
  columns asked, a first pass gathers every field of the values, and one that
  shows up only during the copy fails the read (the store changed meanwhile).
  The key is the vector: a row's `key` column, or the first column typed as a
  dense vector, and a vector of another size than the store's is refused with
  its row. A plain load is `SET`, which replaces an entry with the same vector.
  By mode, Insert sets after checking none of the batch's keys exists; Update
  sets the given fields of entries that exist, keeping the others (a null
  removes the field); Upsert does both; Replace clears the store and loads. The
  read filter is a condition as `WHERE` takes it: `(lang = es)`. `copy_native`
  and `clone_script` are not implemented, so the migration's Clone mode isn't
  offered; "Clone table…" works through the generic path (live).
- **Ahnlich AI.** The same, by the original input, which the store's model
  embeds on `SET`. The input comes back only from a store made with
  `STOREORIGINAL`: without it a read of `key` fails with that reason (the
  fields still read), and Insert, Update, Upsert and the sync by rows are
  refused, because they find entries by their input. Replace and plain loads
  work. Update and Upsert delete the entry (`DELKEY` by input) before setting
  it whole: the model's vector for the same text changes with the batch it was
  embedded in, so a second `SET` could add a second entry. The proxy's own
  `UPSERT` matches by a condition, not by key, and isn't used. Live with
  `all-minilm-l6-v2`.
- **HelixDB.** Each request is its own transaction, so a transfer or a sync
  isn't atomic: what was written before a failure stays, and running the sync
  again finishes it. Reads page a label by `$id` (500 elements a request) with
  every property. The server numbers each element it creates: `$id` can't be
  written or kept when copying, and nodes and edges have separate id
  sequences. An edge needs `$from` and `$to`, the ids of nodes that exist.
  The write modes match rows by a key: `$id`, or properties (a null removes
  the property). Insert, Update, Upsert and Replace all work. The sync by rows
  hashes the key's buckets in DBine, because HelixDB can't sum or hash on the
  server, and takes no range buckets: grouping by ranges would mean reading the
  whole label to find its smallest and largest value. Pgvector to HelixDB is
  tested live (v0.0.19).
- **Weaviate.** No transactions, so a transfer or a sync isn't atomic: what
  was written before a failure stays, and a batch that fails part of its
  objects says which. Reads page the collection (or one tenant) with
  Weaviate's cursor over its gRPC API (`after`; every property by name, the
  vectors as bytes), vectors included, with typed cells: `int` an integer,
  `number` a float, `date` a timestamp with its zone, `blob` bytes, `uuid` a
  UUID; lists, objects, geo coordinates, phone numbers and references (their
  beacons) go as JSON, a dense vector as its JSON array. A read with a filter
  (a sync's buckets, a subset, the user's `where`) pages by keyset on the id
  instead, because Weaviate's cursor takes no filter and a `where` with a
  `sort` only sorts the first `limit` objects that pass it (checked on 1.41);
  the filter is Weaviate's own `where`, as GraphQL or REST's JSON write it,
  or gRPC's `Filters` as JSON. Writes stay REST batches
  (`/v1/batch/objects`, which isn't deprecated). Live on 1.41, with GraphQL
  and with it off.
  **Insert** fails if an object with that id exists (use Update or Upsert); a
  row without an id gets a new UUID, so retrying such a load duplicates the
  objects. The key of a write is always `id`. Update patches the objects that
  exist: a null property is removed, and a null vector is left as it is, with
  a note (Weaviate can't remove one). `copy_native` and `clone_script` are not
  implemented, as in Qdrant, so the migration's Clone mode isn't offered;
  "Clone…" works through the generic path. Live on 1.41.
- **Redis, Valkey, Dragonfly.** No transactions that roll back: if a command
  in an `EXEC` fails (`WRONGTYPE`), the rest of the window stays written, is
  counted and the load fails naming the rows. The filter is not supported
  (key or pattern only). Module types are read with the default read.
- **etcd.** The filter is not supported. The load never overwrites an existing
  key. A null key or value is rejected (etcd has neither).
- **Neo4j, Memgraph.** See "Bulk load" for relationships, leap seconds, dates
  and Memgraph bytes. Decimals and UUIDs go as text and maps or mixed lists
  as JSON text; only labels are loaded.
- **Amazon Neptune.** Not tested live. Read-only (HTTP JSON): see "Bulk
  load".
- **OrientDB.** Each class is read and written separately (not its
  subclasses).
- **InfluxDB.** No compression in loads. A row becomes a point: it requires a
  `time`/`_time` column. They fail with `Unsupported`, before losing anything:
  a point without fields, `NaN` or infinity, an unsigned integer greater than
  `i64` in 1.x, tag names or values that line protocol cannot carry, and in
  2.x the names Flux reserves.
- **TDengine.** It does not use line protocol (it decides the types itself). A
  timestamp finer than the database's precision, `NaN` or an infinity are
  rejected. A statement that spans several subtables is not atomic.
- **IoTDB and TimechoDB.** Tree model only. The REST API returns a `BLOB` as
  UTF-8 text, so a binary that is not UTF-8 is altered on **read** (writing it
  goes through SQL with `X'…'`). A timestamp finer than the server's precision
  is rejected (it is the key: two rows would collapse). Before 1.3.3 there is
  no `TIMESTAMP`, `DATE` or `BLOB`. Version 2.x was tested live
  (`dbine-test-iotdb2`, port 27150), except the transfer with 2.x's new
  types: that test leaves the container out of memory.
- **ksqlDB.** There is no rollback: rows already inserted stay, a retry
  duplicates, and if the server rejects a request unexpectedly, the rows of
  that request are uncertain. `NaN` is rejected. An ordinary `CREATE TABLE` is
  not read to the end (it only answers push queries) and gives `Unsupported`.
  A `TIME` loses milliseconds.

**Power BI.** A model is a **source** only. A table is read whole by its
driver's batched read (`read_batches`): `executeDaxQueries` in one stream
after counting the rows with `COUNTROWS`; `executeQueries` in pages by a
unique column, else by `TOPNSKIP` over every column up to 2,000,000 rows.
A read that comes back with fewer rows than counted, a table that changed
while it was read, or one that no API call can read whole, fails with the
reason: it is never returned partial. A model's types map as in
[Compare schemas](#compare-schemas) (a model read with only
`COLUMNSTATISTICS()` types its numbers as Double). Not tried against a
tenant.

**Shared by all**

- The source is always read-only, also in direct copy.
- Loads never replace existing rows: a key that is already there fails the
  load in the engines that detect it (Cosmos, DynamoDB, Couchbase, CouchDB,
  etcd, Solr, Qdrant, Chroma, Milvus, Phoenix).
- When the load fails or is cancelled, requests that were already on their
  way are awaited before returning control, so nothing is committed
  afterwards. Where the engine has no transactions (Cassandra, Redis,
  MongoDB, ksqlDB, TDengine…), what was already committed stays and the error
  says so.

## Data compare

"Comparar datos" reads both tables whole with each engine's batched read
(`read_batches`, the typed read of the [bulk transfer](#bulk-transfer-migrating-data)),
paged the way each engine pages (server cursors, Elasticsearch's point in
time, Solr's cursor, Cassandra's and MongoDB's paging…), so every engine
compares whole tables; past 250,000 rows or 256 MB a side, through the local
DuckDB (`docs/data-compare.md`).

Tested against real servers (`dbine-test-*` containers): SQL Server and
PostgreSQL with 1,000,000 rows a side, SQL Server against PostgreSQL with
300,000, and MySQL, ClickHouse, Cassandra, MongoDB, Elasticsearch and Solr
with 30,000 rows a side (more than one page or scroll of each); DuckDB in the
unit tests and through its driver host. The other engines use the same read
the migration uses and are not tested live for the compare.

**Ahnlich** can't sum or hash entries on the server, nor filter them by a hash of their key, so DBine does both while it pages each store: the sync by rows buckets entries by the FNV-1a of the vector's `float32` bits, modulo the number of buckets (two keys are the same entry exactly when Ahnlich says so), and sums each row's hash per bucket. Only the changed buckets are read again and applied (`SET`, and `DELKEY` for keys the source doesn't have). Range buckets are refused: a vector has no smaller or larger (`key_range` says so). There are no transactions: what was applied stays, and running the sync again finishes it. Data compare takes `key` as its default key. **Ahnlich AI** does the same by the FNV-1a of the input's bytes, and needs `STOREORIGINAL`. Live (the sync by rows, on both).

**Qdrant** has no server-side hashing, so the sync by rows (`delta_summary`,
the migration's Sync mode) sums each point's hash in DBine while it scrolls,
grouped in buckets by a hash of the point id: it reads both collections
whole. Range buckets are refused (Qdrant can't give the smallest and largest id
without reading every point). There are no transactions: the changes apply as
they are read, and if the sync is cut what was applied stays; running it
again finishes it. Checked live on 1.20.2.

**Chroma** can't sum, hash or filter records by id on the server either, so
its sync by rows pages both collections and hashes each record in DBine, in
buckets of a hash of the id. The hash takes the record's compared columns
(nested JSON with its keys sorted, the embedding's numbers at six
significant digits). A cosine collection keeps its embeddings normalized and
gives them back with float32 rounding (`2` reads as `1.9999999`), so a copy
never matches its source to the last digit. Range buckets are refused: its
ids are text and Chroma can't give the smallest or the largest one without
reading every record. A record that differs is deleted and added again
whole, so metadata keys the source doesn't have go too. There are no
transactions: what was applied before a failure stays, and running the sync
again finishes it. Checked live on 1.4.4.

**Pinecone** can't sum or hash records on the server either, so the sync by
rows sums each record's hash in DBine while it reads, grouped in buckets by a
hash of the record id; each side reads its namespace once. Range buckets are
refused: its ids are text, with no range. A pod index can't list ids, so it is
read by query, up to 10,000 records. There are no transactions: the changes
apply as they are read, and if the sync is cut what was applied stays;
running it again finishes it.

**LanceDB** is embedded, so its sync by rows is computed while LanceDB scans the table (only the key and the compared columns are read): the rows' cells are hashed and summed in buckets by a hash of the key. Range buckets aren't offered: LanceDB can't give a key's range without scanning the column, so the sync groups by hash. The changed buckets travel in the read's filter. The sync inserts or updates the source's rows in one `merge_insert` (one commit) and then deletes the target's keys the source doesn't have (another commit), so it isn't one transaction; running it again finishes a cut one.
**Faiss** is read in DBine, which groups the records in range buckets of the id and hashes each bucket. The result is the same sync by rows as in the other engines; where the index has no ids of its own, the ids are positions.

**Milvus** can't sum or hash entities on the server either, so the sync by rows
sums each entity's hash in DBine while it pages through the collection by
primary key, grouped in buckets by a hash of the key (FNV-1a): it reads both
collections whole. Range buckets are refused (Milvus can't give a key range
without reading every entity). There are no transactions: the changes apply as
they are read, and if the sync is cut what was applied stays; running it
again finishes it. Checked live on 2.6.27.

**HelixDB** can't sum or hash elements on the server either, so the sync by rows hashes a key of properties (never `$id`, which doesn't survive a copy) in DBine while it pages the label by `$id`. Range buckets are refused: they would need the whole label read to find its smallest and largest value. Each request is one transaction, and running the sync again finishes one that was cut.

**Weaviate** can't sum or hash objects on the server either, nor filter them
by a hash of their id, so the sync by rows (`delta_summary`, the migration's
Sync mode) does both in DBine while it reads each collection (or tenant) once
with the cursor. The buckets are a hash of the object's id (FNV-1a of the
UUID, modulo the number of buckets); the changed buckets go to the read as a
filter. Range buckets are refused: ids are UUIDs, with no integer range
(`key_range` says so, and the sync groups by hash). Each source row is written
whole in a batch (a new id, or another hash) or left alone, and the target's
ids the source doesn't have are deleted. There are no transactions: what was
applied before a failure stays, and running the sync again finishes it.
Checked live on 1.41.

Where the read is not batched, the compare reads the grid's browse query
with no row limit, streamed, as before (one query for the whole table):

- **kdb+** on a read-only connection to a server without `reval` (the
  compare always reads read-only): `select[4294967295] from t`, which q
  answers in one message.
- **CouchDB** views; **Couchbase** and **Cosmos DB** objects that aren't
  collections; **OrientDB** objects that aren't classes; **TDengine** objects
  that aren't tables, supertables or subtables; **Redis** time series and
  module types. A server that caps the limit of that query answers with its
  own error (not tested live).

**Power BI** is read through `read_batches` as a source: the model's side has
no sync script (it's read-only), and the other side's script, "make the
source match the model", is the other driver's and is not tried; the reverse is
refused with the reason.

### Data compare of two queries

"Comparar con…" and the **Consultas** mode of the data compare
([`data-compare.md`](data-compare.md#comparing-two-queries)) compare the whole
results of two queries, each on any connection. It is app-level, so it works
in **every engine**: a query's whole result comes through the driver's
`execute` on a read-only session, with no new method in the contract. It is
read-only on every engine: a query isn't a table, so there is no sync script.

- **Refused instead of partial:** a result the engine cut (Power BI's
  `executeQueries` cap of 100,000 rows or 1,000,000 values or 15 MB, flagged by
  the driver), a query with more than one result set, a paired column missing
  and a repeated column name.
- **Memory:** a driver host's rows wait, at most 64 MB per side, while the
  compare can't take them, and the host is held; a `duckdb` or `duckdb_files`
  side shares its host with the local DuckDB and can't be held, so a result
  that gets 512 MB ahead of the compare stops it, with a message to narrow the
  query or compare the table.
- **PostgreSQL's types** come only after the run ends: the compare treats the
  text `t` and `f` as booleans, keys included.
- **Tested against real servers** (`data_compare_query_live_tests.rs`,
  `dbine-test-*`): PostgreSQL (through a driver host and in process) against
  SQL Server, with an aggregate and 50,000 detail rows (exact and ±0.01, the
  detail rows through the local DuckDB); MongoDB `find` against PostgreSQL
  with and without NULL igual a vacío; Redis `HGETALL` and `SMEMBERS` against
  PostgreSQL; a T-SQL batch with two results refused; and six writes that
  return rows on read-only PostgreSQL, SQL Server and MongoDB, each refused
  with nothing written. Power BI against SQL Server and PostgreSQL ran on
  fixtures shaped like the service's answers, with a real local DuckDB, exact
  and with tolerance; not against a tenant. The other engines use the same
  path through `execute` and have no live test of the query compare.

| Engine | What is missing | Reason |
|---|---|---|
| Every engine | A sync script, arrows, **Make the right match** | A query isn't a table: there is nothing to insert into or update. Compare tables to get a script. |
| Every engine | A result the engine cut, or with several result sets | The totals would be wrong, so the compare refuses with the reason. |
| Engines whose driver doesn't type results while streaming (PostgreSQL) | Column types in the first rows | The types arrive after the run; the compare reads `t` / `f` as booleans meanwhile. **Explicit pending item** (the driver reporting the types when the row description arrives). |
| Driver hosts | Flow control for the rows of a query | The host protocol has no acknowledgements: the compare holds the host's reader thread instead (64 MB per side), and can't for DuckDB sides (512 MB). **Explicit pending item**: acknowledgements in the host protocol (a versioned change). |

## SSH tunnel, AWS SSM and Kubernetes

All engines that connect over the network can use an SSH tunnel
([`ssh-tunnels.md`](ssh-tunnels.md)), an AWS SSM Session Manager port
forward or a Kubernetes `kubectl port-forward` ([`networking.md`](networking.md)):
each is a local port, so it does not depend on the driver. The same engines
are left out of the three, for the same reasons:

| Engine | Reason |
|---|---|
| SQLite, DuckDB and other local-file engines | There is no server: a file on the machine is opened. |
| LanceDB | A folder is a path on the machine; object storage (`s3://`, `gs://`, `az://`) and LanceDB Cloud and Enterprise (`db://`) are HTTPS services that the LanceDB library reaches itself, with the storage options' credentials or the API key. |
| Faiss | A folder or a file on the machine: nothing goes over the network. |
| ODBC with DSN | The connection is built by the system's ODBC driver from the DSN; DBine does not see the server to redirect it. A tunnel can be used with a DSN that points to `127.0.0.1`. |
| Power BI | It reaches fixed Microsoft cloud hosts over HTTPS: there is no server of yours to tunnel to. A corporate proxy comes from the environment (`HTTPS_PROXY`). |

## Connection encryption

Each engine shows its own TLS options, with its own names and values
(`sslmode`, `Encrypt`, `ssl-mode`…). New connections encrypt and verify the
server's certificate, and each setting can be turned off (a self-signed
certificate, a server without TLS); connections saved before keep what they
did. A certificate the client doesn't trust, or a server that doesn't offer
TLS, says which option to change. The per-engine design is in
[`tls-options.md`](tls-options.md). Each driver declares what it does
(`DriverInfo.tls`, or a TLS mode field), and a registry test
(`every_driver_declares_its_tls`) keeps every engine without TLS listed here.

Always encrypted and verified, with nothing to choose: Amazon Aurora DSQL,
Amazon Keyspaces, Microsoft Fabric Data Warehouse, Oracle Autonomous
Database, Oracle NetSuite (SuiteAnalytics Connect) and Power BI (HTTPS to
fixed Microsoft hosts, with the system's root certificates; no TLS fields and
no certificate pinning).

Decided by the address or the driver's own configuration (`https://` in an
endpoint, the scheme of a URL, the ODBC driver's settings): InterSystems
IRIS, InterSystems Caché and ODBC (genérico).

Not applicable, files on this computer: DuckDB, Archivos CSV / Parquet /
JSON, SQLite, Microsoft Access, Archivos dBase (DBF) and Faiss.

Engines without TLS:

| Engine | Reason |
|---|---|
| H2 (servidor PostgreSQL) (`h2`) | H2's PostgreSQL server has no TLS: it answers the TLS request with "no". |
| Firebird | Firebird has no TLS listener. Its wire protocol is encrypted with its own scheme (SRP sign-in plus wire encryption), which DBine uses. |
| Actian Zen (Pervasive PSQL) (`zen`) | Zen encrypts with its own wire encryption, not TLS, configured in the client and server. |
| Mimer SQL (`mimer`) | Its ODBC client has no TLS option. |
| NuoDB (`nuodb`) | Its ODBC driver has no TLS keywords (TLS is only in its JDBC driver). |
| CUBRID | Its ODBC driver has no TLS option. |

### Legacy TLS (1.0/1.1)

SQL Server (`sqlserver`) connects to servers that only speak TLS 1.0/1.1
(SQL Server 2008, 2008 R2 and 2012 without the TLS 1.2 update), only after
the user says yes for that connection, through a separate driver host with
OpenSSL that is downloaded on first use
([`tls-options.md`](tls-options.md#legacy-tls-10-and-11-for-old-servers)). Azure
SQL, Fabric and Babelfish always speak TLS 1.2+.

Not offered on the other engines. These may also have old servers without
TLS 1.2; none of them gets the option until someone needs it, and each
would follow the SQL Server design (consent per connection, a host of its
own):

| Engine | Old servers without TLS 1.2 |
|---|---|
| MySQL (`mysql` and its family) | MySQL 5.5, 5.6 and 5.7 before 5.7.28 built with yaSSL (Community builds) top out at TLS 1.1. |
| MariaDB (`mariadb`) | MariaDB 5.5 to 10.1 built with yaSSL. |
| Oracle Database (`oracle`) | Oracle 11g R2 without the 2016 TLS 1.2 patches. |
| PostgreSQL family | Servers built against OpenSSL 0.9.8 (PostgreSQL 8.x, early 9.x). |
| Sybase ASE, Informix, Db2 and the other ODBC engines | Old server releases; there the ODBC driver's own TLS decides, not DBine. |

## Locks

The Monitor's locks panel ([`locks.md`](locks.md)). These have locks and
allow terminating sessions: SQL Server, Azure SQL, PostgreSQL, TimescaleDB,
AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, KingbaseES, openGauss,
Greenplum, Cloudberry, Greengage, YugabyteDB, CockroachDB, H2, Redshift,
Yellowbrick, MySQL, MariaDB, Aurora MySQL, TiDB, Oracle, Oracle Autonomous,
SAP HANA, MongoDB, Amazon DocumentDB, Neo4j, Snowflake and, through ODBC,
Db2 LUW, Sybase ASE and SQL Anywhere.

Redshift, Yellowbrick, KingbaseES, Fujitsu, SAP HANA, DocumentDB, Snowflake,
Db2, Sybase ASE and SQL Anywhere were implemented following the vendor's
documentation, without a test server.

| Engine | What is missing | Reason |
|---|---|---|
| Informix, GBase 8s (ODBC) | Terminating sessions | Terminating a session requires `task('onmode','z',…)` from the sysadmin database, which only runs when connected to that database. |
| Babelfish | Everything | Babelfish does not implement over TDS the SQL Server views that report locks (`sys.dm_exec_requests.blocking_session_id`). |
| Microsoft Fabric Data Warehouse | Everything | The warehouse does not expose the lock views or `KILL`. |
| Firebird | Everything | The MON$ tables do not report which transaction or connection blocks another (only that a statement is active); without that there is no lock chain. |
| Materialize | Everything | Materialize has no locks between sessions: it orders reads and writes by timestamps, without locks. |
| RisingWave | Everything | It is a streaming database without interactive write transactions. |
| CrateDB | Everything | It has no transactions or row locks: no session waits for another. |
| Denodo | Everything | It is a virtualization layer: locks happen in the data sources, not in Denodo. |
| OceanBase | Everything | There is no documented, stable lock-wait view accessible through SQL in MySQL mode. |
| SingleStore | Everything | It does not reliably expose through SQL who blocks whom. |
| StarRocks, Doris, VeloDB, Databend, Manticore, GreptimeDB | Everything | Analytical or search engines without row locks between sessions. |
| Db2 for i, Db2 for z/OS (ODBC) | Everything | Their lock-wait views differ from Db2 LUW and could not be validated. |
| Other engines through ODBC | Everything | There is no reliable lock-wait view for that engine through ODBC. |
| FerretDB | Everything | It does not report lock waits or allow terminating operations (it has no `killOp`). |
| Memgraph | Everything | It does not make a transaction wait for another: the second write fails right away with a serialization error. |
| Amazon Neptune | Everything | It does not report locks between transactions. |
| Azure Cosmos DB | Everything | It uses optimistic concurrency with ETags: there are no locks between sessions. |
| Cloud Spanner | Everything | Locks are only seen as historical statistics (`SPANNER_SYS.LOCK_STATS_*`), without who blocks whom live, and another client's transaction cannot be terminated. |
| Databricks | Everything | Delta uses optimistic concurrency: a conflicting write fails, it does not wait. |
| ClickHouse | Everything | There are no transactions or row locks; table lock waits do not say who holds them. |
| Trino, Presto, Starburst | Everything | It is a query engine without locks between queries; the waits are resource group queues. |
| Redis, Valkey, Dragonfly, etcd | Everything | There are no transactions that wait for others: each command runs on its own. |
| Cassandra, ScyllaDB, Amazon Keyspaces | Everything | There are no locks between sessions (lightweight transactions use Paxos, with no visible waits). |
| Elasticsearch, OpenSearch, Solr, Qdrant, Chroma, Milvus | Everything | There are no transactions or locks between clients. |
| Pinecone | Everything | It has no sessions or locks: every HTTP request is independent. |
| Ahnlich, Ahnlich AI | Everything | Ahnlich has no transactions or locks, and its protocol has no call that reports clients blocking each other. |
| HelixDB | Everything | It has no sessions or locks: each HTTP request is independent, and each native query, Cypher statement or SQL statement is a transaction that commits by itself. |
| Weaviate | Everything | It has no transactions, sessions or locks: every request is independent and applies when it arrives. |
| InfluxDB, IoTDB, TDengine, ksqlDB, BigQuery, Athena, Dremio, Drill, Phoenix, Couchbase, CouchDB, DynamoDB, Flight SQL, libSQL, Aurora DSQL | Everything | They do not report lock waits between sessions that can be queried. |
| SQLite, DuckDB | Everything | They are file databases without a server: there are no other sessions to see. |
| LanceDB | Everything | It is embedded, and has no transactions or sessions of other clients to see: each statement makes its own version of the table. |
| Faiss | Everything | A library, not a server: there are no sessions of other clients to list, lock or end. |
| Power BI | Everything | The REST APIs report no sessions or locks; they are XMLA's `DISCOVER_LOCKS` and `DISCOVER_SESSIONS` (out of scope: see [Power BI](#power-bi-semantic-models)). |

## Users and permissions

The **Users and permissions** tab ([`users-and-permissions.md`](users-and-permissions.md)).
These have it:

- **Relational and compatibles:**
  - SQL Server family: SQL Server, Azure SQL, Microsoft Fabric Data Warehouse and Babelfish.
  - PostgreSQL family: PostgreSQL, TimescaleDB, YugabyteDB, openGauss, Cloudberry, Greengage, Greenplum, KingbaseES, EDB, Fujitsu, Yellowbrick, AlloyDB, Cloud SQL, Aurora PostgreSQL, Aurora DSQL, CockroachDB, Materialize, Redshift, CrateDB, H2 and RisingWave.
  - MySQL family: MySQL, Aurora MySQL, Cloud SQL para MySQL, MariaDB, TiDB, OceanBase, SingleStore, StarRocks, Apache Doris, VeloDB and Databend.
  - Others: Oracle, SAP HANA and Firebird.
- **Analytical and cloud:** ClickHouse, Timeplus Proton, Snowflake, Databricks, BigQuery, Cloud Spanner, Trino, Presto, Starburst, Dremio and Power BI (model rights).
- **Documents, graphs and key-value:** MongoDB, FerretDB (users only), Amazon DocumentDB, Couchbase, CouchDB, Azure Cosmos DB, OrientDB, Neo4j, Memgraph, Cassandra, ScyllaDB, Redis, Valkey, Dragonfly and etcd.
- **Search and time series:** Elasticsearch, OpenSearch, Solr, Weaviate (with RBAC), InfluxDB 1.x, TDengine, IoTDB and TimechoDB.
- **Through ODBC:** Db2 LUW, Db2 for i, Db2 for z/OS, Hive/Cloudera, Impala, Vertica, Exasol, Teradata, Sybase ASE, SQL Anywhere, Informix, GBase 8s, Netezza, Altibase, Dameng, CUBRID, Zen, Mimer, MonetDB, IRIS/Caché, MaxDB, NuoDB, HeavyDB, SQream, Ingres, Virtuoso, OpenEdge, Machbase, Ignite and Ocient.

Tested against real servers:

- SQL Server, Babelfish, PostgreSQL, TimescaleDB, YugabyteDB, openGauss, Cloudberry, Greengage, CockroachDB, Materialize, H2 and RisingWave.
- MySQL, MariaDB, TiDB, StarRocks, Apache Doris, Databend, ClickHouse and Oracle.
- MongoDB, Couchbase, Neo4j (Enterprise and Community), Memgraph Community, Cassandra, ScyllaDB, Redis and etcd.
- Elasticsearch, OpenSearch, Solr, InfluxDB, TDengine, IoTDB, OrientDB and Trino.
- Weaviate 1.41, with API keys and RBAC (roles, users, grants, and what each key may do).
- Dremio: only the OSS edition, where permissions are an Enterprise feature.
- Cosmos DB and Aurora DSQL: against the Cosmos emulator and, for DSQL, against a test PostgreSQL.
- Spanner and BigQuery: their emulators run the scripts but do not enforce permissions.

The rest was implemented following the vendor's documentation, with unit tests: HANA, Snowflake, Databricks, Power BI (with fixtures shaped like Microsoft Learn's samples), Fabric, SingleStore, OceanBase, Firebird, CouchDB and the ODBC presets. In the ODBC presets there are catalog details still to be confirmed against a server: Netezza's privilege bits, Teradata's codes and SQream's columns.

| Engine | What is missing | Reason |
|---|---|---|
| Neo4j Community, Memgraph Community | Roles and permissions | They are Enterprise edition features; users are seen and managed. |
| Neo4j, Memgraph, Cassandra, ScyllaDB | "Can grant them to others" | Those engines have no `WITH GRANT OPTION`. |
| Neo4j | Permissions for a user | Neo4j grants permissions to roles only. |
| CockroachDB, Redshift | Permissions on the whole database | The script cannot point to the current database (without a dynamic `DO`); the `GRANT` is written by hand. |
| Redis, Valkey, Dragonfly, etcd, InfluxDB 1.x | Roles (Redis, InfluxDB) / disable (etcd, InfluxDB) | The engine does not have them: permissions go per user (ACL rules in Redis). |
| Elasticsearch, OpenSearch | Adding or removing a single role or privilege | The API rewrites the whole role or user; the script explains it and it is done from the console. |
| MongoDB, CouchDB, Memgraph, OpenSearch (internal users) | Disabling login | The engine has no such option: the password is changed or the user is dropped. |
| FerretDB | Roles and permissions | It does not have them: every user who logs in has full access. |
| InfluxDB 2 and 3 | Everything | They authorize with API tokens, not with users and permissions that can be changed through queries. |
| Amazon Neptune, Amazon Keyspaces | Everything | Access is controlled with AWS IAM, not from the engine. |
| Denodo | Everything | It manages users and roles from its server (VQL/console), not through PostgreSQL SQL. |
| HelixDB | Users, roles, grants and sessions | It has none: a local server asks for no authentication, and Helix Cloud gives API keys of read or of read and write from its dashboard. |
| Weaviate | Roles, users and permissions, on a server without RBAC | Without `AUTHORIZATION_RBAC_ENABLED` there are no roles or permissions: access is given by the API keys of its configuration (`AUTHENTICATION_APIKEY_ALLOWED_KEYS`) or by OIDC, and the tab says so. |
| Weaviate | Passwords; the logins of the API keys of the configuration and of OIDC | Weaviate takes no passwords: it generates each user's API key and shows it once, in the answer to `POST /v1/users/db/<name>` (`rotate-key` makes a new one). Its API doesn't list the users of the configuration's API keys or OIDC: they show only through the roles they hold. |
| Weaviate | Permissions for a user | Weaviate grants permissions to roles only; a user's are its roles'. If a user and a role share a name, the grants shown are the user's. |
| Qdrant | Everything | It has no users or roles on the server: access is given by the API keys of its configuration (`service.api_key`, `service.read_only_api_key`) or by JWTs signed with the admin key, which the server neither stores nor lists. |
| Chroma | Everything | It has no users or roles to administer: its own server checks no credentials, and the API keys of Chroma Cloud are created and revoked in its dashboard. What the connection's key reaches (its tenant and databases, from `/auth/identity`) is read-only in the database's properties. |
| Pinecone | Everything | Its indexes have no users or roles: access is given by the API keys of each project. Keys and their roles are managed with the Admin API, which asks for the OAuth token of a service account, not an API key. |
| Milvus | Changing a user's password; disabling a user; the grant option; granting cluster privileges over anything but "everything" | Milvus changes a password only with the old one, which DBine doesn't have (the tab shows the request to run); it has no way to disable a user and no grant option; its cluster privileges are granted only over the whole server. |
| Ahnlich, Ahnlich AI | Everything | The users are in the server's `--auth-config` file (each with the SHA-256 hash of its key), read when it starts: the protocol neither lists nor changes them, and has no roles or permissions, because every user can do everything. |
| Manticore | Everything | It has no users or permissions. |
| GreptimeDB | Everything | Users come from the server configuration (static provider), not from SQL. |
| SQLite, DuckDB | Everything | They are file databases without users. |
| LanceDB | Everything | It has no users or permissions: in a folder the file system decides, in a bucket the storage credentials, and in LanceDB Cloud and Enterprise the API key. A read-only connection can't tag, restore, or make or drop namespaces: DBine disables those actions. |
| Faiss | Everything | It has no users or permissions: the file system decides, and the connection can be read-only. |
| libSQL | Everything | It authorizes with JWT tokens, not with SQL users. |
| Drill, ksqlDB | Everything | Users come from the server configuration (PAM, JAAS), they are not managed through queries. |
| Flight SQL | Everything | It is a generic protocol: permissions depend on the server behind it. |
| Phoenix | Everything | Its `GRANT`/`REVOKE` (only with `phoenix.acls.enabled`) write HBase ACLs (`hbase:acl`) that cannot be read through SQL: there is no `SHOW GRANTS`, no `SYSTEM` table, and no Avatica metadata with the permissions. Users and groups belong to HBase, Kerberos or LDAP, and Phoenix neither lists them nor reports the current user. |
| Snowflake | Granting permissions to a user | Snowflake grants permissions to roles only: the script does it on a role and explains how to add the user. |
| Databricks | Creating users and groups, passwords, memberships | They are managed in the account or workspace console (SCIM), not with SQL. Unity Catalog has no `WITH GRANT OPTION`. |
| Trino, Presto, Starburst | Users, passwords | Trino has no users of its own (they come from the authenticator); roles and permissions depend on the connector and the configured access control (for example, `hive.security=sql-standard`). |
| Aurora DSQL | Passwords | Login uses IAM tokens; the link to an IAM role is left commented in the script to fill in the ARN. |
| Cloud Spanner | Users, permissions on the whole database, `WITH GRANT OPTION` | Users are IAM principals; Spanner does not have those permissions. |
| BigQuery | Users, groups, project roles | They belong to Google Cloud IAM; project roles need the project name and another API. It is seen per dataset. |
| Athena | Everything | Permissions are managed in IAM and Lake Formation; there is no SQL for that. |
| OrientDB | Server users, roles within roles, `WITH GRANT OPTION` | Server users are in its configuration; OrientDB does not have the rest. |
| Solr | Granting and revoking permissions, roles, disable | `set-permission` and `set-user-role` replace the whole list, so they are done from the console; roles exist only while something names them; basic authentication does not disable users. |
| TDengine | Roles | The engine has no roles. |
| IoTDB | Disable, roles within roles | The engine does not have them. |
| Couchbase | Group members, permissions on a scope, blocking users | SQL++ replaces the whole group list and does not have the rest. It needs Couchbase 8.0 or later; groups and most roles are Enterprise. |
| Azure Cosmos DB | Roles, passwords, disable | They are data-plane users and permissions (resource tokens); Entra ID access control belongs to Azure's control plane. |
| Dremio | Everything in the OSS edition; permissions on a whole space or source | Permissions are Enterprise and Cloud; from the name it is not known whether it goes `ON SPACE` or `ON SOURCE`. |
| Microsoft Fabric Data Warehouse | Passwords, disable, dropping users | Users are Entra ID identities and access is given with workspace roles; `DROP USER` is not documented. |
| Power BI | Creating users, roles and passwords; permissions on tables; granting or revoking Write; service principals | Users and groups are Microsoft Entra ID identities and RLS roles are part of the model's definition (which DBine doesn't write). Rights are the model's (Read, Build, Reshare), one combined right per principal; the API neither adds nor removes Write and takes no service principals; a right held through a workspace role can't be removed. Reading a model's users needs Read, Write and Reshare on it, and each part the account can't read is skipped with a note. Only the model's rights are written (see [Power BI](#power-bi-semantic-models)). |
| Babelfish | `DENY`, permissions on the whole database, `ALTER`/`CONTROL`/`VIEW DEFINITION`, names with `]` | Babelfish rejects them. |
| H2 | Disable, `WITH GRANT OPTION` | H2 does not have them. It lowercases user names. |
| RisingWave | Roles, memberships, permissions on the current database without a name | RisingWave has no roles; permissions on a database are given by choosing it by name. |
| StarRocks, Apache Doris, VeloDB, Databend | Disabling login; in Doris and Databend, `WITH GRANT OPTION`; in Doris, roles within roles | The engines do not have them. In Doris, table permissions are not yet offered from the tab: they are only seen and revoked. |
| SingleStore | A role granted directly to a user | Its model is user → group → role. |
| DynamoDB | Everything | Permissions belong to IAM, a separate service. |
| ODBC: Informix, GBase 8s, Db2 (LUW, i, z/OS), Hive, Impala | Creating users and passwords | Users belong to the operating system, LDAP, Kerberos or RACF. |
| ODBC: Spark, Kyuubi, Access, dBase, Ignite 3, NetSuite, generic ODBC | Everything | Spark and Kyuubi authorize from the catalog or Ranger; Access and dBase have no users; Ignite 3 is configured in the cluster; NetSuite is read-only; with generic ODBC it is not known which engine is behind. |

### What can be granted

The permissions offered to grant come from `Session::privileges()`, each on
the kinds of target it applies to. Where the server has a catalog of them,
the list is read from it (it follows the server's version); if the catalog
can't be read (permissions, an older version), the engine's documented list
is used instead. Every engine still accepts a typed permission.

| Engine | Source |
|---|---|
| SQL Server, Azure SQL | `sys.fn_builtin_permissions` (DATABASE, SCHEMA and OBJECT classes; OBJECT permissions by object type). Tested on `dbine-test-sqlserver` (2022: 131 permissions, `VIEW DATABASE STATE`, `VIEW DATABASE PERFORMANCE STATE`…). |
| Microsoft Fabric, Babelfish | Their documented list, by kind. |
| PostgreSQL, TimescaleDB, YugabyteDB, openGauss, Cloudberry, Greengage, Greenplum, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, KingbaseES, Yellowbrick, Aurora DSQL | `aclexplode(acldefault(…))` per object type (`MAINTAIN` from PostgreSQL 17). openGauss adds its DDL privileges, which its `acldefault` leaves out. |
| CockroachDB | `acldefault` plus its own documented privileges (`REPLICATIONSOURCE`/`REPLICATIONDEST` from 25.2). |
| Redshift, Materialize, CrateDB, H2, RisingWave | Documented list: they have no catalog. |
| MySQL, Aurora MySQL, Cloud SQL for MySQL, MariaDB, TiDB, OceanBase, Doris, VeloDB | `SHOW PRIVILEGES` (with `ALL PRIVILEGES`; not `GRANT OPTION`, `USAGE` nor `PROXY`). OceanBase isn't tested yet (its container needs more memory than was free). |
| StarRocks, SingleStore, Databend | Documented list (StarRocks' `SHOW PRIVILEGES` comes back empty). SingleStore and Databend are untested: no container. |
| ClickHouse, Timeplus Proton | `system.privileges`, by level. |
| Oracle, Oracle Autonomous Database | `SYSTEM_PRIVILEGE_MAP` and `TABLE_PRIVILEGE_MAP`; object privileges by object type as Oracle's GRANT documents them. 23ai's `GRANT … ON SCHEMA` isn't offered (the tab has no schema kind for Oracle). |
| SAP HANA | `SYS.PRIVILEGES` and `SYS.OBJECT_PRIVILEGES`. Not tested on a server: there is no HANA container. |
| Firebird | Documented list, by server version. |
| Snowflake, Databricks, BigQuery, Cloud Spanner, Trino, Starburst, Presto, Dremio | Documented list (none has a catalog). Trino and Dremio filter it by release; BigQuery offers the predefined IAM roles (custom roles are typed). Snowflake and Databricks are untested: no container. |
| OpenSearch, Open Distro | Their action groups (`_plugins/_security/api/actiongroups`); single actions are typed. |
| Couchbase | `/settings/rbac/roles`. |
| CouchDB, Azure Cosmos DB | Documented list. |
| Elasticsearch, Solr | Nothing: the tab doesn't grant on them (role definitions are replaced whole, from the console). |
| Redis, Valkey, Dragonfly | `ACL CAT` and `COMMAND LIST` (`COMMAND` on Dragonfly): `+@category`, `-@category`, `+command`… and the key rules. |
| MongoDB, Amazon DocumentDB | `rolesInfo` with the built-in roles. FerretDB has no roles: nothing. |
| Neo4j | `SHOW SUPPORTED PRIVILEGES` (5.9+), else the documented list. Neo4j Community has no privileges: nothing. |
| Memgraph, Cassandra, ScyllaDB, etcd, OrientDB | Documented list (by server version for Memgraph, Cassandra and ScyllaDB). |
| InfluxDB 1.x, TDengine | Documented list. |
| IoTDB, TimechoDB | `LIST PRIVILEGES OF USER root` when the login can read it, else the documented list. |
| ODBC presets | Each engine's documented list. |
| Power BI | Documented list: Read, Build and Reshare (Write is shown, never granted). |

### Map login

**Map login…** creates a database user for a server login that already
exists ([`users-and-permissions.md`](users-and-permissions.md#map-a-login)).
It only applies where a database user and a server login are separate
principals.

| Engine | Script | Logins offered |
|---|---|---|
| SQL Server | `CREATE USER … FOR LOGIN … [WITH DEFAULT_SCHEMA = …]` | `sys.server_principals` (SQL, Windows and Entra ID logins and groups) with no user of the same SID in the database; not `sa` nor the `##…##` certificate logins. Disabled logins are listed. |
| Babelfish | Same as SQL Server; names with `]` are rejected | Same query, which Babelfish answers. Tested on `dbine-test-babelfish`. |
| Azure SQL Database | Same as SQL Server | From `master` only. From a user database `sys.server_principals` only shows the caller's own login, so the login is typed. |
| Sybase ASE (ODBC) | `exec sp_adduser 'login', 'user'` | `master..syslogins` with no user (`sysusers`) and no alias (`sysalternates`) in the current database. ASE has no default schema. Unit tests only. |

Tested on `dbine-test-sqlserver` and `dbine-test-babelfish`: the login shows
up as unmapped, the script creates the user with that login's SID and the
default schema, and the login leaves the list.

| Engine | Reason it doesn't have it |
|---|---|
| Microsoft Fabric Data Warehouse | It has no logins: users are Microsoft Entra ID identities. |
| PostgreSQL family, MySQL family, Oracle, SAP HANA, Firebird, ClickHouse, Snowflake, the other ODBC presets (SQL Anywhere, Db2, Informix, Teradata…) and the remaining engines with users | The user is the login: a single principal signs in and holds the permissions, so there is no separate server login to map. |
| MongoDB, Amazon DocumentDB | Users are created in each database with their own credentials; there are no server logins. |
| Engines whose users come from IAM, the operating system or the server configuration (Spanner, BigQuery, Databricks, Trino, Hive, Impala…) | The users aren't created from the engine. |

## New schema and drop schema

Create and drop schemas from the explorer ([`schemas.md`](schemas.md)).
Right click on a database → "New schema…" (with owner and permissions on
creation, in a single script that is shown before running it) and on a schema
→ "Drop schema…". Only in engines whose explorer shows schemas.

These have it:

- **SQL Server family:** SQL Server, Azure SQL, Microsoft Fabric Data Warehouse and Babelfish.
- **PostgreSQL family:** PostgreSQL, TimescaleDB, YugabyteDB, openGauss, Cloudberry, Greengage, Greenplum, KingbaseES, EDB, Fujitsu, Yellowbrick, AlloyDB, Cloud SQL, Aurora PostgreSQL, Aurora DSQL, CockroachDB, Materialize, Redshift, RisingWave and H2.
- **Analytical and cloud:** Snowflake, Databricks, Trino, Presto, Starburst, Dremio (folders) and Cloud Spanner.
- **Others:** DuckDB, Arrow Flight SQL, Couchbase (scopes), Apache Phoenix and KDB+ (namespaces).
- **Through ODBC:** Db2 LUW, Db2 for i, Hive/Cloudera, Impala, Spark, Kyuubi, Vertica, Exasol, Netezza, Dameng, MonetDB, Mimer, MaxDB, NuoDB, Ignite 3, SQream and Ocient.

**Empty schemas in the explorer.** A newly created schema, with no objects,
shows up in the tree in all engines with "New schema", because they list
their schemas:

- **SQL Server family:** `sys.schemas`. In Babelfish it only returns `dbo`,
  `guest` and the user schemas.
- **PostgreSQL family:** `pg_namespace`; H2 and CrateDB,
  `information_schema.schemata`. In openGauss, each user's personal schema is
  listed as a user schema. Materialize lists only the current database and
  the `mz_*` ones.
- **Analytical and cloud:** Snowflake, Databricks
  (`<catalog>.information_schema.schemata`), Trino, Presto, Starburst,
  Dremio (folders), Cloud Spanner and Aurora DSQL.
- **Others:** DuckDB (without the `system` catalog), Flight SQL
  (`GetDbSchemas`; if the server does not answer it, schemas come from the
  tables again), Couchbase (scopes), Phoenix and KDB+ (the root's namespaces
  that are dictionaries).
- **Through ODBC:** Db2 LUW and Db2 for i, Vertica, Exasol, Dameng, MonetDB,
  Mimer, MaxDB, NuoDB, SQream and Hive/Cloudera/Impala/Spark/Kyuubi, with
  each one's catalog query; Netezza, Ocient and Ignite 3, with the ODBC
  driver's `SQLTables`.

System schemas are marked and the tree hides them while they have no
objects: `sys`, `INFORMATION_SCHEMA`, `guest` and those of a fixed `db_*`
role in SQL Server (so a user schema owned by a `db_*` role also counts as
system), plus `queryinsights` in Fabric; `pg_catalog`, `information_schema`
and each engine's own in the PostgreSQL family (`_timescaledb_*`,
`timescaledb_information` and `timescaledb_experimental` in TimescaleDB;
`crdb_internal` and `pg_extension` in CockroachDB; `mz_*` in Materialize;
`rw_catalog` in RisingWave); `information_schema`, `pg_catalog` and `sys` in
Flight SQL; `_system` in Couchbase. In the ODBC presets, Db2, Vertica and
MonetDB use the catalog's own mark, and Netezza, Ocient and Ignite 3, the
preset's list.

In SAP HANA and Oracle, schemas are the explorer's databases and are listed
even when empty (`SYS.SCHEMAS` in HANA; `ALL_USERS` in Oracle, except in 11g,
where only users with objects appear). Denodo has no schemas. In engines
without "New schema" that show schemas, a schema appears when it has its
first object, because it comes from the object list.

**Permission to create.** "New schema…" is disabled when the server says the
user cannot create schemas: SQL Server and Azure SQL
(`HAS_PERMS_BY_NAME(…, 'CREATE SCHEMA')`), the PostgreSQL family (`CREATE` on
the database), Cloud Spanner (`databases.updateDdl`), Aurora DSQL, Db2 LUW
(`DBADM`) and SAP HANA. It stays enabled without a check in Fabric,
Babelfish, RisingWave, H2 (except administrators: `ALTER ANY SCHEMA` is not
read), Snowflake (except with the system roles), Databricks, Trino and
Dremio.

### Engines without "New schema"

| Engine | Reason |
|---|---|
| Oracle | A schema is a user with a password: it is created and dropped from "Users and permissions". |
| MySQL family (MySQL, Aurora MySQL, Cloud SQL para MySQL, MariaDB, TiDB, OceanBase, SingleStore, StarRocks, Apache Doris, VeloDB, Databend) | The schema is the database: it is created with "New database". |
| SAP HANA | HANA schemas are the explorer's databases: they are created and dropped with "New database" and "Delete database". Pending: choosing the owner (`OWNED BY`) and permissions from "New database". |
| Firebird | It has no schemas before version 6.0. Pending: showing and creating them in Firebird 6.0. |
| Generic ODBC | It is not known which engine is behind. |
| ODBC: Sybase ASE, SQL Anywhere, Informix, GBase 8s, Altibase, Ingres, OpenEdge, Machbase | The schema is the user who owns the objects: it is created with the user, from "Users and permissions". |
| ODBC: Teradata | A schema is a database with its own space (`CREATE DATABASE … PERM`), not a simple object. |
| ODBC: Db2 for z/OS, IRIS/Caché, Virtuoso, Ignite 2 | The schema is an implicit qualifier: it appears when the first object that names it is created. |
| ODBC: CUBRID, Zen, Access, dBase, HeavyDB | They have no schemas. |
| ODBC: NetSuite (SuiteAnalytics Connect) | It is read-only. |
| Amazon Athena | The explorer has no schema level: Glue databases are the explorer's databases (Athena calls the database a schema). |
| Google BigQuery | The explorer has no schema level: datasets (what BigQuery calls a schema) are the explorer's databases. |
| SQLite, libSQL | They have no schemas: attached databases (`ATTACH`) are separate files, not schemas created with SQL. |
| ClickHouse | It only has databases, no schemas: they are created with "New database". |
| DuckDB: file queries | There is no database to store a schema in: files are read in an in-memory database. |
| Calcite Avatica (generic Phoenix) | The DDL is that of the engine behind the Avatica server, and it is not known which one it is. |
| CrateDB | It has no `CREATE SCHEMA` or `DROP SCHEMA`: a schema exists while it has some table. |
| Denodo | It has no schemas: a virtual database contains its views directly. |
| Power BI | A model has no schemas: tables are objects of the model. |
| The other document, key-value, search, vector and time series engines; Cassandra, ScyllaDB (keyspaces), Apache Drill (workspaces) | Their explorer has no schema level. |

### Differences by engine

| Engine | What is missing | Reason |
|---|---|---|
| SQL Server, Azure SQL, Microsoft Fabric, Babelfish | Dropping with its contents | T-SQL's `DROP SCHEMA` has no `CASCADE` and refuses while the schema has objects: they have to be dropped or moved first. |
| SQL Server, Azure SQL | The `UNMASK` permission on a schema | Only SQL Server 2022 and later accept it; it is not offered. |
| KDB+ | Owner and permissions | kdb+ namespaces have neither. |
| SQL Server, Azure SQL | Changing the owner after granting | The owner goes in `CREATE SCHEMA … AUTHORIZATION`: `ALTER AUTHORIZATION ON SCHEMA` deletes all the permissions already granted on the schema (verified live). Whoever creates without being `db_owner` needs `CREATE SCHEMA`, `IMPERSONATE` on the owner user (or `ALTER` on the owner role) and to be a member of `db_securityadmin` to grant on the schema being handed over. |
| Microsoft Fabric | Choosing the owner | `AUTHORIZATION` could not be verified without a warehouse; the schema stays in the creator's name. |
| Babelfish | "With grant option", names with `]` and permissions other than SELECT, INSERT, UPDATE, DELETE, REFERENCES and EXECUTE | Babelfish rejects `GRANT … ON SCHEMA … WITH GRANT OPTION` and does not read `]]` inside brackets. It also has no `ALTER AUTHORIZATION` on schemas and rejects `GRANT CREATE SCHEMA`: whoever creates needs `db_ddladmin` and `db_securityadmin`. |
| Materialize | "With grant option" | Materialize does not have it. It does not accept `AUTHORIZATION` either: the owner is assigned afterwards with `ALTER SCHEMA … OWNER TO`. |
| H2 | "With grant option" | H2 does not have it. Permissions on a schema are SELECT, INSERT, UPDATE and DELETE. Only an administrator creates schemas. |
| RisingWave, Redshift, H2 | A role or group as owner | The owner has to be a user and the owner list shows only users (RisingWave has no roles; Redshift rejects a group with a message; in H2 2.1, a role as owner leaves the database unable to open). |
| ODBC: Db2 LUW | Dropping with its contents | Db2's `DROP SCHEMA` only accepts `RESTRICT` (empty schema). |
| ODBC: SQream, Ocient | Dropping with its contents | `DROP SCHEMA` only drops an empty schema. |
| ODBC: Db2 for i, Mimer, MaxDB, NuoDB, Ignite 3, SQream, Ocient, Spark, Kyuubi | Choosing the owner | The schema stays in the creator's name (Spark and Kyuubi have no owner). |
| ODBC: Db2 LUW | Permissions on creation, without `ACCESSCTRL` | The owner goes in `CREATE SCHEMA … AUTHORIZATION` and the following `GRANT … ON SCHEMA` need `ACCESSCTRL` or `SECADM`: a `DBADM` without `ACCESSCTRL` creates the schema but fails when granting. Pending: handing over the owner at the end (`TRANSFER OWNERSHIP`). Untested: there is no Db2 container. |
| ODBC: Db2 LUW, Vertica, Netezza, Dameng | A role as owner | Only a user can own a schema (`AUTHORIZATION` names a user): the owner list shows only users. |
| ODBC: Hive, Cloudera, Netezza, Dameng, MonetDB, Mimer, NuoDB, Ignite 3, Ocient, Spark, Kyuubi, Db2 for i | Permissions on creation | Pending: the permissions script does not yet write `GRANT` on a schema in these engines (MonetDB has no per-schema permissions: the owner is given). |
| ODBC: MaxDB, SQream, Exasol | "With grant option" | Their permissions on a schema do not have it (Exasol does not grant object permissions with the option to grant them). The form shows the option anyway and the script rejects it in the preview; the same happens in H2, Materialize, Babelfish and Cloud Spanner. Pending: have `SchemaSpec` say whether the engine has it, in order to hide it. |
| ODBC: Vertica, Impala | `ALL` together with other permissions | `ALL` already includes them; it is chosen alone. Impala writes one `GRANT` per permission. |
| ODBC: Hive, Cloudera, Impala | Names with spaces or symbols | Database names only accept letters, numbers and `_`. |
| Presto | Choosing the owner, permissions on creation and dropping with its contents | Presto does not accept `AUTHORIZATION` or `ON SCHEMA`, and `DROP SCHEMA … CASCADE` is "not yet supported": it only drops an empty schema. |
| Trino, Starburst | Nothing, but it depends on the catalog | Owner, permissions and `CASCADE` are accepted or rejected by the connector. The owner is changed at the end of the script (`ALTER SCHEMA … SET AUTHORIZATION`); the `memory` catalog rejects that change, roles and permissions ("does not support permission management"). |
| Snowflake | Dropping only if empty | Snowflake's `DROP SCHEMA` always drops the contents (`RESTRICT` only stops for foreign keys from other schemas); the script warns about it. |
| Snowflake | A user as owner | The owner is always a role (`GRANT OWNERSHIP … TO ROLE … COPY CURRENT GRANTS`, at the end of the script to keep the permissions just granted): the owner list shows only roles. |
| Databricks | `WITH GRANT OPTION` | Unity Catalog does not have it: "with grant option" also grants `MANAGE` on the schema. |
| Dremio | Choosing the owner and dropping with its contents | A schema is a folder: it has no owner clause (it is the `OWNERSHIP` permission) or `CASCADE`. Folders are only created in catalog sources (Nessie, Iceberg REST, Arctic), not in spaces. |
| Dremio | Dropping a folder with a dot in its name, inside a source | The space or source comes from the database where the menu was opened, whole even if it has dots (`@ana.b`). The following folders are given by INFORMATION_SCHEMA with unquoted dots (`source.a.b`), the same for folder `a.b` as for `a` › `b`, so they are taken as nested folders. Spaces do not allow dots in their folders; in a source, folder `a.b` is dropped by writing the script with quotes (`source."a.b"`). |
| Dremio | "With grant option" | Dremio has no `WITH GRANT OPTION`: `MANAGE GRANTS` on the folder is also granted. Permissions on folders belong to Dremio Enterprise and Cloud; in the OSS edition they fail when run. |
| Google Cloud Spanner | Choosing the owner and dropping with its contents | Named schemas have no owner and `DROP SCHEMA` only drops an empty one. |
| Google Cloud Spanner | Permissions on creation, in the emulator | `USAGE` is offered (`GRANT USAGE ON SCHEMA … TO ROLE`, from fine-grained access control); the emulator rejects it when run. The live test verifies that rejection; against real Spanner it runs with `DBINE_TEST_SPANNER_SCHEMA_GRANTS=1` (untested: there is no instance). No "with grant option": Spanner does not have it. |
| DuckDB | Choosing the owner and permissions on creation | DuckDB has no users or permissions. |
| Arrow Flight SQL | Choosing the owner and permissions on creation | The engine's users cannot be listed over Flight SQL. |
| Arrow Flight SQL | Catalog where the menu was opened, outside DuckDB | The script writes the schema with its catalog (`"catalog"."schema"`). It is only verified that a DuckDB server (GizmoSQL) accepts it; with other engines (Doris, DataFusion, Dremio) it was not tested. With DuckDB behind, the session also sets the catalog with `USE` on connect, so if the catalog no longer exists the connection fails ("couldn't open the catalog"). |
| Couchbase | Choosing the owner and dropping only if empty | A schema is a scope (`bucket.scope`; the name comes completed with the bucket where the menu was opened). It has no owner and `DROP SCOPE` always drops its collections: "with its contents" has to be checked. |
| Couchbase | Permissions on creation, in Community Edition | Roles on a scope (`` GRANT … ON default:`bucket`.`scope` ``) belong to Enterprise Edition: Community rejects them when run ("Role … is not valid"). Untested on Enterprise (there is no container): the syntax is covered by unit tests. |
| Apache Phoenix | Choosing the owner and dropping with its contents | No owner and no `CASCADE`: `DROP SCHEMA` only drops an empty schema. It needs `phoenix.schema.isNamespaceMappingEnabled`. |
| Apache Phoenix | Names with spaces, symbols or non-ASCII letters | A schema is an HBase namespace: only ASCII letters, numbers and `_` (Phoenix does not accept `"` in a name either). Pending: DBine still accepts accented letters or `ñ`, which HBase rejects on run. |
| Apache Phoenix | Permissions on lowercase schemas | Permissions are HBase ACLs (R, W, X, C, A; they need `phoenix.acls.enabled`) and `GRANT … ON SCHEMA` uppercases the name: they are only granted on schemas with an uppercase name. "With grant option" adds the A (admin) permission, which is the one that allows granting in HBase. |
| Aurora DSQL | Dropping with its contents | DSQL runs one DDL statement per transaction and does not drop objects in cascade; the empty schema is dropped. Untested on real DSQL (there is no emulator). |

Tested against real servers (create with owner and permissions, check them in
the catalog, reject dropping a schema with objects, and drop):

- SQL Server 2022 (with a creator who is neither `db_owner` nor `sysadmin`)
  and Babelfish 5.4 (with a creator who is only in `db_ddladmin` and
  `db_securityadmin`): user and role owner, permissions and empty schemas in
  the list, with system ones marked.
- PostgreSQL 16, TimescaleDB, YugabyteDB, CockroachDB, openGauss, Greengage,
  Materialize, RisingWave and H2, with a creator who is not a superuser (in
  H2, an administrator), and the empty schema in the list.
- Trino, Presto, Cloud Spanner (emulator) and Aurora DSQL (against a test
  PostgreSQL, with a creator who is not a superuser).
- Dremio OSS: the rejection in `$scratch`, the syntax and an empty folder of
  a space, listed and dropped; there is no catalog source in the container.
- Oracle and SAP HANA (the explorer's databases): Oracle lists empty
  schemas; HANA, with unit tests only.
- DuckDB, Arrow Flight SQL (GizmoSQL) and Couchbase Community.

Not tested against a server, with unit tests following the vendor's
documentation:

- Azure SQL, Fabric and Redshift.
- Snowflake, Databricks, Couchbase Enterprise and real Spanner.
- Arrow Flight SQL with engines other than DuckDB.
- Apache Phoenix: the live test exists, but it still has to be confirmed
  against the test container.
- The ODBC presets: there are no containers or ODBC drivers for those
  engines.

## Create databases: options

"New database" ([`create-databases.md`](create-databases.md)) offers advanced
options, with "Show script" and suggestions from the server, in: SQL Server
and Azure SQL; the PostgreSQL family (PostgreSQL, TimescaleDB, EDB, Fujitsu,
AlloyDB, Cloud SQL, Aurora, KingbaseES, Greenplum, Cloudberry, Greengage,
YugabyteDB, openGauss, CockroachDB, Redshift, RisingWave and Yellowbrick); the
MySQL family (MySQL, MariaDB, TiDB, OceanBase, SingleStore, StarRocks, Doris,
VeloDB and GreptimeDB); Oracle, SAP HANA, Firebird, Sybase ASE and Netezza
(through ODBC); ClickHouse, Snowflake, BigQuery, Databricks, Athena and Cloud
Spanner; Cassandra, ScyllaDB, Amazon Keyspaces, Couchbase, CouchDB, OrientDB,
InfluxDB 1, 2 and 3, IoTDB, TDengine, Neo4j, Cosmos DB and Milvus (its database
properties; Milvus drops only an empty database, never `default`).

**Tested against real servers** (each driver's `tests/create_database.rs`):
SQL Server; PostgreSQL, TimescaleDB, openGauss, YugabyteDB, Greengage,
CockroachDB and RisingWave; MySQL, MariaDB, TiDB and GreptimeDB; Oracle,
Firebird, ClickHouse, Cassandra, Couchbase (Community), CouchDB, OrientDB,
InfluxDB 1, 2 and 3, IoTDB 1 and 2, TDengine, Neo4j Enterprise and Milvus 2.6.27. BigQuery
and Spanner, against their emulators. Materialize and StarRocks, only
creation without options.

**Not verified against a real server** (they follow the vendor's
documentation): Azure SQL, Snowflake, Databricks, Athena, Redshift,
Yellowbrick, KingbaseES, Greenplum, Cloudberry, OceanBase, SingleStore, Doris,
SAP HANA, Sybase ASE, Netezza, Cosmos DB, ScyllaDB, Amazon Keyspaces and
Timeplus. EDB, Fujitsu, AlloyDB, Cloud SQL and Aurora use the same code as
PostgreSQL.

| Engine | What is missing | Reason |
|---|---|---|
| Materialize | options | `CREATE DATABASE` only takes the name. |
| Databend | options | `CREATE DATABASE` takes an `ENGINE` with a single useful value. |
| Memgraph | options | `CREATE DATABASE` only takes the name. |
| Timeplus Proton | options | `CREATE DATABASE` only takes the name. |
| Dremio | options | `CREATE` only takes the name. |
| Microsoft Fabric | options | Databases are created from its portal. |
| Babelfish | options | Babelfish's T-SQL has no `CREATE DATABASE` options. |
| Neptune | create databases | A single database per cluster: there is nothing to create. |
| MongoDB | create databases | Databases are created on their own when the first document is written. |
| DuckDB | options | The database is a file; showing its path in "Show script" requires changing the contract. See pending items. |
| Generic ODBC | options | It is not known which engine is behind, so a `CREATE DATABASE` with options cannot be built. |
| Trino | create databases | It does not create databases from DBine. See pending items (schemas). |
| Apache Drill, Apache Phoenix | create databases | They do not create databases from DBine. |
| Aurora DSQL | create databases | It does not create databases from DBine. |
| Arrow Flight SQL | create databases | It does not create databases from DBine. |
| Qdrant | create and drop databases | It has no database level: its collections live right under the server and DBine shows one database, `default`. A collection is made with `PUT /collections/<name>` and dropped with `DELETE /collections/<name>`. |
| Chroma | Renaming a database; changing any of its options | Creating and dropping databases is there: they are the tenant's Chroma databases (`POST` and `DELETE /databases…`). A database has only its name, and Chroma has no call to rename it: create a new one, copy each collection (Clone table) and drop the old one. |
| Pinecone | Changing a namespace after it is made; a script that doesn't depend on the project's indexes | A namespace has no settings to change. DBine makes it in every serverless index of the project with `POST /indexes/<index>/namespaces`, one request per index, so the script depends on the indexes there are. A pod index makes its namespace when its first record is written. |
| Ahnlich, Ahnlich AI | create and drop databases | There is no database level: the stores live in schemas right under the server and DBine shows one database, `default`. A schema is made with its first store (`CREATESTORE <store> DIMENSION <n> SCHEMA <schema>`) and dropped with `DROPSCHEMA`. |
| HelixDB | create, drop and alter databases | One graph per server (or per Helix Cloud database, created in its dashboard or with `helix cloud`): DBine shows one database, `default`. The server is configured with environment variables at start (`HELIX_DATA_DIR`, `S3_BUCKET`, the memory and cache limits). |
| Weaviate | create and drop databases | It has no database level: its collections live right under the server and DBine shows one database, `default`. A collection is made with `POST /v1/schema` and dropped with `DELETE /v1/schema/<Collection>`. |
| Elasticsearch, Solr | create databases | They do not create databases from DBine. |
| DynamoDB, ksqlDB, etcd, Redis | create databases | They do not create databases from DBine. |
| SQLite, libSQL | create databases | They do not create databases from DBine. |
| H2 | create databases | It creates the database when connecting to a new name (with `-ifNotExists`). |
| CrateDB | create databases | A single database per cluster: it is organized in schemas. |
| Denodo | create databases | Databases are created from Denodo. |
| Manticore | create databases | It has no databases. |
| Db2, Informix, Teradata | create databases | They do not create databases from DBine. See pending items. |
| Power BI | create databases | A model is published from Power BI Desktop or created in Fabric from a definition, which DBine doesn't write. Deleting one is **Delete database**, and renaming and describing it are offered (see [Power BI](#power-bi-semantic-models)). |

**Explicit pending items:**

- **Db2, Informix and Teradata:** database creation has to be enabled first
  in their drivers; only then does it make sense to offer them options.
- **DuckDB:** the contract (`create_database_script`) would need to be able
  to show the path of the file that is going to be created.
- **Spanner with PostgreSQL dialect:** the driver speaks GoogleSQL, so it
  could not use the database it creates. Dialect support is needed in the
  driver.
- **Trino schemas:** their options need a schema options contract, which does
  not exist yet.
- **IoTDB 2:** orphaned TTL rules are left behind when dropping a database.
  It is a known bug, unresolved.

## Backups

The **Backups** tab ([`backups.md`](backups.md)).

**DBine copies** work in all engines. They are a script with the structure
and data in a local file, and are restored by running it.

**Server backups** are the engine's own. The engines in the table have them;
those not in it only have DBine copies.

| Engine | Backup | Restore | Delete | History | Tested against a server |
|---|---|---|---|---|---|
| SQL Server (and Managed Instance) | `BACKUP DATABASE/LOG`: full, differential or log, to disk or to a URL | Yes, under another name (moves the files) or over the existing one, in single-user mode | No | `msdb` | Yes (2022) |
| SAP HANA | `BACKUP DATA`: full, differential or incremental; file or Backint | Yes, from SYSTEMDB (`RECOVER DATA … CLEAR LOG`) | Yes (`BACKUP CATALOG DELETE`) | `M_BACKUP_CATALOG` | No |
| Oracle, Oracle Autonomous | Data Pump (`DBMS_DATAPUMP`) of a schema | Yes, with schema remapping | Yes (`UTL_FILE.FREMOVE`) | Data Pump jobs; in Autonomous, the `.dmp` files too | Yes (23 Free) |
| CockroachDB | `BACKUP … INTO`: full or incremental, of the database or the cluster | Yes, under another name | No | Backup jobs | Yes |
| CrateDB | `CREATE SNAPSHOT` | Yes | Yes | `sys.snapshots` | Yes |
| H2 | `SCRIPT TO` / `BACKUP TO` | Yes, of the `SCRIPT` format (`RUNSCRIPT`) | No | No | Yes |
| MySQL | `CLONE LOCAL DATA DIRECTORY` | No | No | The last clone | Yes (8.4) |
| TiDB | `BACKUP DATABASE` | Yes, under the same name | No | `SHOW BACKUPS` | Yes |
| SingleStore | `BACKUP DATABASE`: full or differential; local, S3, GCS or Azure | Yes, under another name | No | `MV_BACKUP_HISTORY` | No |
| OceanBase | `ALTER SYSTEM BACKUP` (of the tenant) | No | No | Backup jobs | No |
| StarRocks, Apache Doris | `BACKUP SNAPSHOT` to a repository | Yes | No | `SHOW SNAPSHOT` | StarRocks yes; Doris no |
| Manticore | `BACKUP TABLE` | No | No | No | Yes |
| GreptimeDB | `COPY DATABASE TO` | Yes, into tables that already exist | No | No | Yes |
| ClickHouse | `BACKUP DATABASE` to a disk, a path or S3; incremental | Yes, under another name | No | `system.backups` | Yes |
| DuckDB | `EXPORT DATABASE` (Parquet or CSV) | Yes (`IMPORT DATABASE`) | No | No | Yes |
| SQLite | `VACUUM INTO` | No | No | No | Yes |
| Snowflake | Backup sets or instant clone (`CLONE`) | Yes, into a new database or replacing the current one (`SWAP`) | Yes (in backup sets, only the oldest) | Backup sets and clones | No |
| Databricks | `DEEP CLONE` of each Delta table in a schema, in an SQL scripting block | Yes | Yes | Backup schemas | No |
| BigQuery | Snapshots of all the dataset's tables (`CREATE SNAPSHOT TABLE`) | Yes (`CLONE`) | Yes | `TABLE_SNAPSHOTS` | No |
| Cloud Spanner | `CREATE BACKUP` (DBine statement; uses the admin API) | Yes, into a new database | Yes | Backup list | No (the emulator has no backups) |
| DynamoDB | `CREATE BACKUP` (DBine statement; uses the DynamoDB API) | Yes, into a new table | Yes | Backup list | No (DynamoDB Local has no backups) |
| Amazon Keyspaces | Turns on point-in-time recovery for the tables | Yes, into a new table | Yes (turns it off) | Tables with recovery on | No |
| Memgraph | `CREATE SNAPSHOT` | Yes (`RECOVER SNAPSHOT`; replaces everything) | No | `SHOW SNAPSHOTS` | Yes |
| Redis, Valkey, Dragonfly | `BGSAVE` / `SAVE` | No | No | The last save | Yes |
| etcd | `snapshot save`: the snapshot stays on this machine | No | No | No | Yes |
| Elasticsearch, OpenSearch | Snapshots | Yes, under another name | Yes | Snapshots of each repository | Yes (Open Distro no) |
| Solr | Collections (SolrCloud) or cores (standalone) | Yes | Yes | In standalone, only the last one | Yes |
| Qdrant | Snapshots of a collection or of the whole storage | A collection's, into the same collection or a new one, from the server's snapshots folder (`file://`) or a URL. A full-storage one only when the server starts (`--storage-snapshot`): it is listed as not restorable | Yes | Every snapshot, newest first | Yes (1.20.2) |
| Pinecone | A serverless index's backups, and a pod index's collections | A backup restores into a new index, through a restore job; a collection, into a new pod index | Yes | The project's backups and collections | Against Pinecone's 2026-04 OpenAPI spec and the in-crate stand-in; Pinecone Local has no backups, so what a server without them answers is tested live |
| LanceDB | A tag on a version of a table (`CREATE TAG`); every table's versions (the newest 50) and tags are listed | Yes: `RESTORE TABLE … TO VERSION n` or `TO TAG 'x'` makes a new version equal to the old one (the later ones stay in the history), or a shallow clone of it in another table (`CREATE TABLE … CLONE … AT …`) | Tags (`DROP TAG`); a single version only with `OPTIMIZE … PRUNE` | Every version and tag of each table | Yes (local folder) |
| Faiss | A copy of each index file and its sidecar in `.faiss-backups`, beside the indexes (one index, or all of them) | Yes: it replaces the index with the copy | Yes | Every copy, with its index and date | Yes (local folder) |
| Milvus | Snapshots of a collection, with a name and a description (Milvus 3.0 and later) | Into a new collection, a job that `jobs/snapshot/list` follows | Yes | The snapshots of each collection, as `<collection>/<snapshot>` | Refused with the reason on 2.6.27; snapshots checked on 3.0.6 |
| Weaviate | A backup of every collection or of those it includes or leaves out (`include`, `exclude`), with their objects, vectors and tenants, through the server's backup module: `backup-filesystem`, `backup-s3`, `backup-gcs` or `backup-azure`. Weaviate makes it in the background: the script asks for its status right after | Into collections that don't exist (each keeps its name; `include` and `exclude` choose which), then its status | Cancels a backup that is still running; a finished one can't be deleted | Every backup of every backend the server has enabled, newest first | Yes (1.41, `backup-filesystem`) |
| Db2 LUW (ODBC) | `ADMIN_CMD('BACKUP DATABASE …')` | No | No | `DB_HISTORY` | No |
| Sybase ASE (ODBC) | `DUMP DATABASE` | Yes (`LOAD` + `ONLINE`) | No | No | No |
| SQL Anywhere, MonetDB, Virtuoso, Machbase (ODBC) | Each engine's backup command | No | No | No | No |
| Informix, GBase 8s (ODBC) | `task('ontape archive' / 'onbar')` | No | No | ON-Bar and level-0 files | No |
| Db2 for i (ODBC) | `SAVLIB` to a save file | Yes (`RSTLIB`) | Yes | `SAVE_FILE_INFO` | No |
| Vertica (ODBC) | `SAVE RESTORE POINT` (Eon 24.1+) | No | Yes | Restore points | No |
| Mimer, Dameng (ODBC) | Each engine's backup command | No | No | Yes | No |

**What is missing and why:**

| Engine | What is missing | Reason |
|---|---|---|
| PostgreSQL, TimescaleDB, EDB, Fujitsu, KingbaseES, openGauss | Server backups | They are done with client tools (`pg_dump`, `pg_basebackup`, `gs_basebackup`), not with SQL. |
| Redshift, Aurora PostgreSQL, Aurora MySQL, Aurora DSQL | Server backups | Snapshots are handled from the AWS API or console. |
| Cloud SQL, AlloyDB | Server backups | They are handled from the Google Cloud API or console. |
| Azure SQL Database | Server backups | The service makes its own backups; point-in-time restore is done from the portal or the API. |
| Microsoft Fabric, Babelfish | Server backups | They have no `BACKUP` or `RESTORE`. |
| YugabyteDB, Greenplum, Cloudberry, Greengage, Yellowbrick, RisingWave | Server backups | They are done with their own tools (`yb-admin`, `gpbackup`, `ybbackup`, `risectl`). |
| Materialize | Server backups | It does not store data of its own: its state is rebuilt from the sources. |
| Denodo | Server backups | It exports its metadata with its own tool; there is no server backup through SQL. |
| MariaDB, Databend | Server backups | They are done with tools (`mariadb-backup`, `bendsave`). MariaDB's `BACKUP STAGE` only locks the server for those tools. |
| Cloud SQL para MySQL, VeloDB | Server backups | They belong to the provider (console or API). |
| MySQL, Manticore, OceanBase | Restore | MySQL: the server is restarted with `--datadir` pointing to the copy. Manticore: `manticore-backup --restore` with the server stopped. OceanBase: restoring creates a new tenant from the sys tenant. |
| TiDB | Restoring under another name | TiDB restores under the original name and the tables must not exist. |
| MySQL, TiDB, SingleStore, OceanBase, StarRocks, Doris, Manticore, GreptimeDB, ClickHouse, CockroachDB | Deleting a backup | There is no statement for that: the folder or object is deleted in storage. |
| SQL Server | Deleting a backup | SQL cannot delete a `.bak` (`xp_delete_file` is not documented), and `sp_delete_database_backuphistory` deletes the database's whole history. |
| SQL Server | Restoring backups split across several files | They show in the history, but are not restored from DBine. |
| Timeplus Proton | Server backups | `BACKUP` writes empty metadata and `RESTORE` fails (tested on 3.0.31). |
| libSQL / Turso | Server backups | The server rejects `VACUUM INTO`; point-in-time restore belongs to the platform's API. |
| SQLite, Redis, etcd | Restore | There is no SQL or command for that: the file is replaced with the database or the server stopped. |
| Firebird | Server backups | `gbak` and `nbackup` only work through the Services API, which the driver's client does not implement. |
| MongoDB, FerretDB, Amazon DocumentDB | Server backups | There is no server command: `mongodump` is a client tool and Atlas and DocumentDB backups belong to the provider. |
| Neo4j | Server backups | `neo4j-admin database backup` (Enterprise), outside Cypher. |
| Amazon Neptune | Server backups | They are handled from the AWS API. |
| Cassandra, ScyllaDB | Server backups | Snapshots are made with `nodetool` (JMX) or ScyllaDB's REST API, not with CQL. |
| Memgraph | Deleting a snapshot | There is no command: old ones are discarded according to the configured retention. |
| InfluxDB 1, 2, 3 | Server backups | v1: `influxd backup` uses a separate RPC port. v2: the backup API is several HTTP transfers assembled by the `influx` client, and Cloud has no API. v3: the data are Parquet files in object storage. |
| CouchDB | Server backups | It has no backup API. `_replicate` asks for URLs with credentials inside the script, and DBine does not put passwords in scripts. |
| Couchbase | Server backups | The backup service is Enterprise edition only, on its own port; Community only has `cbbackupmgr`. |
| TDengine | Server backups | The open edition uses `taosdump`; Enterprise, taosX. Neither is SQL. |
| IoTDB | Server backups | It has no backup statement: the data directories are copied or external tools are used. |
| Dremio | Server backups | They are done with `dremio-admin backup`, a command-line tool on the server. |
| Azure Cosmos DB | Server backups | Backups and point-in-time restore belong to Azure's control plane, which cannot be reached with the account key. |
| OrientDB | Server backups | `BACKUP` and `EXPORT DATABASE` are console commands; SQL rejects them. |
| Athena | Server backups | It queries data in S3; protecting it is S3's job (versioning, replication) or AWS Backup. |
| Trino, Presto, Starburst, Drill, Flight SQL | Server backups | They are query engines without data of their own: backups belong to the storage behind them. |
| Phoenix | Server backups | They are HBase snapshots (shell or admin API), outside the scope of SQL. |
| ksqlDB | Server backups | Its state lives in Kafka topics. |
| Db2 LUW, SQL Anywhere, Informix, Vertica, MonetDB, Virtuoso, Dameng, Machbase, Mimer (ODBC) | Restore | Restoring is done with tools or with the server stopped (Db2: `RESTORE` is a CLP command that `ADMIN_CMD` does not run). |
| Db2 for z/OS, Teradata, Netezza, Exasol, IRIS, OpenEdge, Ingres, CUBRID, Zen, MaxDB, NuoDB, Ignite, Ocient, SQream, HeavyDB, Altibase (ODBC) | Server backups | They are done with their own tools or outside SQL. On z/OS, `DSNUTILU` returns the result in an output parameter that the script runner does not bind. |
| Hive, Impala, Spark, Kyuubi (ODBC) | Server backups | The data lives in HDFS or S3. Hive only has `EXPORT TABLE`, one table at a time. |
| Access, dBase, NetSuite, generic ODBC | Server backups | Access and dBase: the file is copied. NetSuite: it is read-only. Generic ODBC: it is not known which engine is behind. |
| Qdrant | Restoring a full-storage snapshot; downloading a snapshot | Qdrant restores a full-storage snapshot only at start (`qdrant --storage-snapshot <file>`), not through its API. The contract has no download action: the entry's location is the download URL, which is asked for with the API key. |
| Chroma | Server backups | Its API has no backup call: Chroma's own server keeps its data in its persistence directory, which is copied with the server stopped. Chroma Cloud's forks, the only native backups, are no longer offered: only Chroma Cloud had them, and it is shutting down. |
| Pinecone | Downloading a backup; restoring into the same index | Pinecone keeps its backups itself and its API has no download; a restore always creates a new index. |
| LanceDB | Deleting one version; a copy of the data | A tag only names a version of the table's own files, so it undoes a bad write but doesn't survive losing the table or its folder; a shallow clone reads the original's files too. Old versions without a tag go with the cleanup (`OPTIMIZE … PRUNE`, by age), never one by one. |
| Faiss | A copy outside the folder | The copies live in `.faiss-backups` beside the indexes, so losing the folder loses them too. A copy of the folder keeps them elsewhere. |
| Milvus | Backups on Milvus 2.x; a backup of the whole database | Snapshots arrived in Milvus 3.0: on 2.x the tab says so and points to the separate `milvus-backup` tool, which DBine doesn't run. A snapshot is of one collection. |
| Ahnlich, Ahnlich AI | Backups and restore | The protocol has no backup call. The server saves its data to disk only when started with `--enable-persistence` (to the file of `--persist-location`, every `--persistence-interval` milliseconds) and loads it at start: a backup is a copy of that file. DBine can copy the stores to another database or export them. |
| HelixDB | Backup, restore, delete and history | Its API has no backup call: the data lives in the storage the server is configured with (local disk, S3, GCS or Azure), and it is backed up by copying that storage with the server stopped, or with the provider's snapshots. |
| Weaviate | Deleting a finished backup; restoring over collections that exist | Weaviate has no call that deletes a finished backup: its files stay in the backend (`DELETE /v1/backups/<backend>/<id>` only cancels one in progress). A restore creates each collection with its own name and is refused if one exists: drop it first. |
| Weaviate | Backups through `s3`, `gcs` and `azure` | **Explicit pending item.** Only `backup-filesystem` was run against a server; the other three modules need a bucket or a container the test machine doesn't have, and follow Weaviate's documentation. |
| Power BI | Server backups and the DBine copy | The REST APIs have no backup call; semantic model backup and restore are XMLA commands on capacity, with an ADLS Gen2 account attached. A DBine copy needs the DDL and inserts that a model doesn't take. |

**Not tested against a server, to be confirmed:**
- **Databricks:** that the statement execution API accepts a `BEGIN … END` block.
- **ODBC:** the backup syntax of the presets in the table, written following the vendor's documentation.

### Progress and remaining time

A server backup or restore runs as a background task (**Tasks** panel), with the elapsed time in all engines. The script runs as a single statement, so progress comes from the engine's own views: DBine reads them every 2 s from a second session while the script runs. With a known total, the task also shows an **estimate of the remaining time**, calculated from the last minute's pace (it appears after 5 s; if progress stalls, the estimate grows). If the progress query fails (for example, without permission on the view), polling stops and the task goes on without a percentage.

| Engine | What it reports | Where it comes from | How the operation is recognized |
|---|---|---|---|
| SQL Server (and Managed Instance) | Backup and restore, in %; the post-backup check (`RESTORE VERIFYONLY`) appears as its own stage, with its estimate | `percent_complete` of `sys.dm_exec_requests` | By the `@@SPID` of the session that runs the script. The quick file reads before restoring (`FILELISTONLY`, `HEADERONLY`) are not counted. |
| Oracle, Oracle Autonomous | Data Pump export and import, in % | `percent_done` of the job (what `expdp ATTACH=` shows), with `DBMS_DATAPUMP.ATTACH` and `DETACH` right after | The user's running export or import job. The percentage advances as each object finishes: a schema that is one big table jumps from 0 to 99. `v$session_longops` receives no Data Pump rows in 23ai Free. In Autonomous Database the same query is used; untested against a server. |
| CockroachDB | Backup and restore, in % | `fraction_completed` of `SHOW JOBS` | The user's `BACKUP` or `RESTORE` job created since the script started. |
| MySQL | Backup (`CLONE LOCAL`), in bytes copied over the estimate | `performance_schema.clone_progress` | The clone in progress that started after the script. |
| TiDB | Backup and restore, in % | `SHOW BACKUPS` / `SHOW RESTORES` | By the `CONNECTION_ID()` of the session that runs the script. |
| SAP HANA | Backup (`BACKUP DATA`), in bytes transferred over the total | `M_BACKUP_PROGRESS` | The most recent backup in progress: if two run at once, the last one is shown. Untested against a server. |

**No progress, and why:**

| Engine | What is missing | Reason |
|---|---|---|
| SAP HANA | Restore progress | `RECOVER DATA` runs from SYSTEMDB with the database stopped; `M_BACKUP_PROGRESS` only reports backups. |
| OceanBase, StarRocks, Apache Doris, Redis, Valkey, Dragonfly | Backup progress | The statement (`ALTER SYSTEM BACKUP`, `BACKUP SNAPSHOT`, `BGSAVE`) returns right away and the backup continues on the server: its status is seen in the history. |
| CrateDB, H2, Manticore, GreptimeDB, DuckDB, SQLite, Memgraph, etcd, Solr, Snowflake, Databricks, BigQuery, Cloud Spanner, DynamoDB, Amazon Keyspaces, ODBC presets | Backup and restore progress | The engine does not publish the operation's progress while it runs: the task shows only the elapsed time. |
| Qdrant | Backup and restore progress | **Explicit pending item.** Snapshots show as running processes in the Monitor with no percentage, and DBine reads no progress for them. |
| Weaviate | Backup and restore progress | **Explicit pending item.** The tab shows the status Weaviate reports (a backup is restorable when it is `SUCCESS`), and DBine reads no percentage. |
| SingleStore, ClickHouse, Elasticsearch, OpenSearch | Backup and restore progress | Explicit pending item: `MV_BACKUP_STATUS` (SingleStore), `system.backups` (ClickHouse) and `_snapshot/_status` (Elasticsearch, OpenSearch) could give the progress; what they report during the operation still has to be verified against a server. |

## Clone table

"Clone…" (explorer context menu) copies a table next to the original, under
another name, with its structure and its data. The clone is exact or it is not
made: what cannot be copied identically is rejected before anything is
written, with the reason, and the explorer does not offer the option where it
does not apply.

| Engine | What | Reason |
|---|---|---|
| HelixDB | Not cloned | The nodes of a label are not copied without their edges, and a copy can't keep `$id` (the server numbers new elements), so its edges would point at other nodes. "Clone…" is refused for every graph engine. |
| Neo4j, Memgraph, Neptune | Not cloned | The nodes of a label are not copied without their relationships. |
| Redis, Valkey, Dragonfly, etcd | Not cloned | A key-value engine has no tables: each key is a standalone value. |
| ksqlDB | Not cloned | The data lives in Kafka topics: cloning the stream or table does not faithfully copy its messages. |
| InfluxDB 2 | Not cloned | Flux cannot drop a measurement (dropping is another API, `/api/v2/delete`): if the copy failed halfway, the clone could not be undone. Pending: a way to drop a measurement from the driver. |
| InfluxDB 3 | Not cloned | Its SQL is read-only and does not drop tables (dropping is another API, `/api/v3/configure/table`): same reason as InfluxDB 2. Pending, same as InfluxDB 2. |
| TDengine | Supertables and subtables are not cloned | The rows of a supertable live in subtables with their own name (`tbname`) and tags: the clone would need subtables with other names. A cloned subtable would be another subtable of the same supertable and its rows would appear twice in queries over it. |
| IoTDB | Series with aliases, tags or attributes, and series that are views | DBine does not read them yet in the device structure; the clone is rejected with the list of series. Pending: reading and recreating them. |
| Cassandra, ScyllaDB, Keyspaces | Tables with `counter` columns | A counter only changes by adding (`UPDATE … SET c = c + n`), not with `INSERT`, and a retry of the addition would duplicate the value. |
| CouchDB | Not cloned | Its documents (`_all_docs`) are the whole database, not a table inside it: the clone would be another database. To copy it, create another database and use "Migrate…". |
| Power BI | Not cloned | The clone's table would have to be written, and a model has no row API or table DDL from DBine. |

**Particulars:**
- **LanceDB:** it has no `clone_script` either, so "Clone…" goes through the app's generic path. A shallow clone of one version, which reads the original's files, is `CREATE TABLE b CLONE a [AT <version> | AT TAG '<tag>']` in the console or **Restore** into another table in Backups.
- **Faiss:** its clone script creates each index with its own factory string and copies the index whole into it, with the sidecar.
- **Qdrant:** it has no `clone_script`: "Clone…" goes through the app's generic
  path, and the copy came out with the same points, vector configuration and
  payload indexes (checked live on 1.20.2).
- **Chroma:** it has no `clone_script` or `copy_native`: "Clone…" goes through
  the app's generic path (the schema, a whole-collection read and the bulk
  load), and the copy came out with the same records, embeddings and index
  (checked live on 1.4.4).
- **Pinecone:** it has no `clone_script` or `copy_native`: "Clone…" goes through
  the app's generic path, on vector and document indexes (vector indexes
  checked live on Pinecone Local; document indexes against the in-crate
  stand-in, because Pinecone Local has no API 2026-07).
- **Milvus:** it has no `clone_script`: "Clone…" goes through the app's generic
  path (checked live on 2.6.27).
- **Ahnlich, Ahnlich AI:** no `clone_script`: "Clone…" goes through the app's generic path (the store's schema, the read and the bulk load). The AI proxy's clone keeps the store's models and indexes, then loads the entries by their original input. Checked live on both.
- **Weaviate:** it has no `clone_script` either: "Clone…" goes through the
  app's generic path (its schema, `table_ddl`, a whole-object read and the
  bulk load). The copy comes out with the same objects, vectors and
  properties (checked live on 1.41).
- **TDengine:** the clone of a normal table is created with its own `SHOW CREATE TABLE`
  (composite key, encoding, compression and level of each column, `TTL`,
  comment) and is compared against it before copying the rows.
- **IoTDB:** the new device's name is a single level (letters without
  accents, numbers and `_`); if there are already series of another device
  under that path (for example `px.inner` when cloning as `px`), it is
  rejected, because dropping the clone (`DELETE TIMESERIES px.**`) would also
  take the other's.
- **InfluxDB 1:** the measurement is created with its first points; tags remain
  tags and fields keep their type (it is compared after the copy). The default
  retention policy is copied; if the measurement has points in another one, it
  is rejected. Without copying the data there is no clone (a measurement
  without points does not exist).
- **Cassandra, ScyllaDB, Keyspaces:** the name only allows letters without
  accents, numbers and `_`. Each row's TTL and write time (`writetime`)
  cannot be copied: in the clone, rows expire according to the table's default
  TTL (or do not expire) and their write time is that of the copy. The result
  of the clone warns about it.
- **Document and search engines** (MongoDB, FerretDB, DocumentDB,
  Couchbase, Cosmos DB, Elasticsearch, OpenSearch, Solr): whole documents are
  copied, with all their fields (not only those the structure sample saw) and
  their metadata (`_id` and routing in Elasticsearch/OpenSearch).
- **MongoDB, FerretDB, DocumentDB:** the clone is built under a name of its
  own (`<name>__dbine_tmp_<hash>`) and renamed at the end: if someone else
  created the collection with that name in the meantime, the clone is
  discarded and the other one's is left intact. Time series cannot be renamed
  and are built under their final name. Indexes with simple collation on a
  collection with a default collation are recreated with
  `{locale: "simple"}` (text ones included).
- **Elasticsearch, OpenSearch:** the full mapping is copied
  (`dynamic_templates`, `_routing`, `runtime`, `_meta`…) and all the index
  settings except those the server carries by itself (uuid, creation date,
  version). Ingest pipelines (`default_pipeline`, `final_pipeline`) and write
  blocks (`index.blocks.*`) are applied after copying the documents, which
  already went through the pipeline once. The clone is not added to the
  original's aliases or to its lifecycle policy (ILM/ISM); the result of the
  clone warns about it.

## Actions according to the user's permissions

Before offering an action that needs privileges, DBine asks the server what
the connected user can do. If the permission is missing, the button or menu
option shows disabled, with a tooltip that names what is missing. It is
queried once per connection and database, and again on reconnect.

The actions that are checked are: making a native backup, restoring it, the
profiler, terminating sessions from the Monitor, creating and dropping
databases, managing users and permissions, and creating schemas (which
engines check it is in [New schema and drop schema](#new-schema-and-drop-schema)).

The rule is never to disable an action the user could actually perform. When
the engine does not allow knowing for certain (permissions that arrive
through roles that cannot be resolved, per-resource permissions, IAM
systems), the action stays enabled and the server answers. The check looks at
the server's permissions; DBine's read-only mode is applied separately
(ClickHouse and the document and search engines also report it as a missing
permission).

### What is checked in each engine

| Engine | What is checked | How |
|---|---|---|
| SQL Server | All | `HAS_PERMS_BY_NAME` and `IS_SRVROLEMEMBER` in a single query. |
| Milvus | Backup, restore (only on 3.0, where snapshots exist), create and drop databases, manage security | The privileges of the user's roles: `CreateSnapshot`, `RestoreSnapshot`, `CreateDatabase`, `DropDatabase`, `CreateOwnership`, `DropOwnership`, `ManageOwnership` and `UpdateUser`, or the groups that hold them, or the `admin` role. |
| Azure SQL Database | Backup, profiler, terminate sessions, users | `VIEW DATABASE STATE`, `KILL DATABASE CONNECTION`, `ALTER ANY USER`. |
| Oracle | All | `SESSION_PRIVS`, `SESSION_ROLES` and the permissions on the V$ views. |
| SAP HANA | All | `EFFECTIVE_PRIVILEGES`, which includes what arrives through roles. |
| Snowflake | Only with the system roles (ACCOUNTADMIN, SYSADMIN, USERADMIN); dropping a database depends on the owner | `IS_ROLE_IN_SESSION`. |
| PostgreSQL and derivatives (TimescaleDB, YugabyteDB, AlloyDB, Cloud SQL, Aurora, EDB, Fujitsu, KingbaseES, Greenplum, Cloudberry, Greengage) | Profiler, terminate sessions, create and drop databases, users | Role attributes and membership in `pg_read_all_stats` and `pg_signal_backend`. |
| openGauss | Profiler, terminate sessions, create and drop databases, users | SYSADMIN, MONADMIN and the role attributes. |
| CockroachDB | All | `admin` role, role options, system privileges and the database's grants. |
| Materialize | Create databases, users | `has_system_privilege`. |
| H2 | Backup, restore, profiler, terminate sessions, users | Administrator rights. |
| MySQL, MariaDB, TiDB (and Aurora MySQL, Cloud SQL) | Profiler, terminate sessions, create and drop databases, users; backup in MySQL and TiDB, restore in TiDB | `SHOW GRANTS`, which includes the active roles. |
| StarRocks | Only with the system roles | `CURRENT_ROLE()`. |
| ClickHouse | All the ones it offers | `CHECK GRANT`, which takes roles and `readonly` mode into account. |
| Firebird | Profiler, create and drop databases, users | SYSDBA, RDB$ADMIN role, database owner and system privileges (Firebird 4+). |
| SQLite | Backup | It is disabled with `PRAGMA query_only`. |
| DuckDB | Restore, create databases | They are disabled if the database was opened read-only. |
| BigQuery, Cloud Spanner | Backup, restore, create and drop databases, users; profiler only to enable | `testIamPermissions`. |
| Aurora DSQL | Users | Role attributes. |
| Athena | Profiler | If AWS denies `athena:ListQueryExecutions`. |
| Trino, Presto, Starburst | Profiler | If the server rejects the query list. |
| Dremio | Create and drop spaces, profiler, users | In OSS everyone is an administrator; in Enterprise, `sys.privileges` and roles. |
| Apache Drill | Profiler | Drill administrator when authentication is on. |
| etcd | Backup, users | `root` role when authentication is on. |
| Db2 LUW, SAP ASE (ODBC) | Backup, terminate sessions, users; in ASE also restore and create and drop databases | The user's authorities (Db2) and the login's roles (ASE). |
| Redis, Valkey, Dragonfly | Backup, profiler, users | `ACL DRYRUN`, without running the commands. |
| Cassandra, ScyllaDB | Profiler, create and drop keyspaces, users | Superuser and `LIST ALL PERMISSIONS`, with inherited roles. |
| Neo4j | Profiler, terminate sessions, create and drop databases, users | `SHOW USER PRIVILEGES` in Enterprise; Community has no roles. |
| Memgraph | Backup, restore, profiler, create and drop databases, users | The user's privileges in Enterprise. |
| InfluxDB | 1.x: profiler, create and drop databases, users; 2.x: create and drop buckets; 3.x: profiler, create and drop databases | Administrator user (1.x), authorizations (2.x), administrator token (3.x). |
| IoTDB | Profiler, create and drop databases, users | `LIST PRIVILEGES OF USER`, with roles. |
| TDengine | Only to enable | The superuser enables everything; it is never disabled (see below). |
| MongoDB, FerretDB, Amazon DocumentDB | Profiler, terminate sessions, create and drop databases, users | `connectionStatus` with `showPrivileges`, which includes roles. |
| Elasticsearch | Backup, restore, profiler, users | `_security/user/_has_privileges`. |
| OpenSearch | Profiler, users; everything with the `all_access` role | `authinfo` and test reads of `_tasks` and of the internal users. |
| Solr | Backup, restore, users | The user's roles and authorization rules. |
| CouchDB | Create and drop databases; users only to enable | `_admin` role and the database's administrators. |
| Couchbase | Profiler, create and drop buckets, users | `checkPermissions`, which includes all roles. |
| OrientDB | Create and drop databases, users; only to enable | Server user or role with all permissions. |
| Power BI | Delete the model (write permission on it), users and permissions | The model's `Write` right from its metadata; managing security is checked by reading the model's users (it needs Read, Write and Reshare). Backup, restore, profiler, ending sessions, creating databases and schemas are denied with the reason (XMLA or no API). |

Flight SQL, ksqlDB, Phoenix and libSQL have none of these actions.

### What cannot be checked

| Engine | What stays enabled without a check | Reason |
|---|---|---|
| Babelfish, Microsoft Fabric | Everything | `HAS_PERMS_BY_NAME` is not reliable in those variants. |
| Azure SQL Database | Create and drop databases | It is decided in `master` (dbmanager role), which a connection to another database does not see. |
| Snowflake | What arrives through custom roles | Reading the account privileges of custom roles requires walking the whole hierarchy with `SHOW GRANTS` or `ACCOUNT_USAGE`, which lags by hours. |
| Oracle | Permission on the Data Pump DIRECTORY | The directory is chosen in the backup form. |
| Redshift, RisingWave | Users, profiler, terminate sessions and drop databases for those who are not superusers | RBAC system privileges are not read. |
| CrateDB | What arrives through roles | The AL privilege granted to a role is not followed. |
| Materialize | Drop databases and profiler for those who are not superusers | The database owner and membership in `mz_monitor` are not read. |
| CockroachDB | Profiler and terminate sessions without the system privilege | A non-admin user cannot read their own role options. |
| OceanBase, SingleStore, Doris, VeloDB | Everything | Their permission model could not be verified: there is no test server. |
| Databend, GreptimeDB, Manticore | Everything | Different permission model (Manticore has no users). |
| StarRocks | What arrives through custom roles | Only the system roles are read. |
| Firebird | Dropping a database other than the connected one; creating databases in Firebird 4+ when the privilege is not seen | A system privilege granted by a role in the security database is not seen from the connected database. |
| ClickHouse before 24.5, Timeplus | Everything | They do not have `CHECK GRANT`. |
| SQLite, DuckDB | The backup's target folder | It is chosen at backup time. |
| Qdrant | Create and drop databases, terminate sessions, users | Those actions don't exist in Qdrant (no databases, sessions or users), so they stay enabled and unchecked. |
| Chroma | Terminate sessions, users | Those actions don't exist in Chroma (no sessions or users), so they stay enabled and unchecked. |
| Pinecone | Everything | The API key's permissions can't be read with the key itself: its keys and their roles belong to the Admin API, which needs the OAuth token of a service account. The actions stay enabled and the server answers. |
| LanceDB | Everything except backup, restore, and creating and dropping databases | It has no users or permissions. Those four follow whether the connection is read-only. |
| Faiss | Everything except the commands that change an index, and backup, restore and delete of a backup | It has no users or permissions. Those follow whether the connection is read-only. |
| Ahnlich, Ahnlich AI | Every action | Ahnlich has no roles or permissions: each user can do everything its protocol offers, so there is nothing to check, and the actions stay enabled. |
| HelixDB | Everything | It has no users or roles to ask, and no databases or sessions: every action stays enabled and unchecked. |
| Weaviate | Create and drop databases, terminate sessions | Those actions don't exist in Weaviate (no databases or sessions), so they stay enabled and unchecked. |
| libSQL | Everything | A Turso read-only token cannot be detected without writing. |
| Athena | Create and drop databases | IAM has no cheap check for the caller, and Glue has no simulation. |
| Databricks | Everything except enabling the profiler for administrators | Unity Catalog does not tell the user their own privileges, and querying them through SQL would wake the warehouse. |
| BigQuery | Drop datasets, restore and users when granted per dataset | The project check does not see per-dataset permissions. |
| Cloud Spanner | Profiler with fine-grained access control | The `spanner_sys_reader` role is not seen from IAM. |
| Trino, Presto, Starburst | Users | They depend on the connector's access control. The profiler shows enabled even if the user only sees their own queries. |
| Dremio | Users in OSS; dropping a space in Enterprise without an owner grant | OSS has no users; the grants list may not show the owner. |
| Other engines through ODBC | Everything | Each engine has its own permission model; generic ODBC does not know which engine is behind. |
| Qdrant | Backup, restore, profiler | With no key, everything is allowed. With a key, `GET /profiler/slow_requests` (it needs manage access) answers 200 for a manage key and 403 for anything less, and a JWT's claims (`access`: manage, read, or read / write per collection) fill in the rest. Nothing is written. |
| Chroma | Create and drop databases | Chroma's own server checks no credentials, so everything is allowed. On Chroma Cloud a key reaches a tenant and some databases (`/auth/identity`) without saying what it may do there: the actions stay enabled and the server answers. The only thing read, without writing, is `indexing_status` of a collection (the local server doesn't implement it), which tells Chroma's own server apart. |
| Weaviate | Every check without RBAC; the profiler | With RBAC on, `GET /v1/users/own-info` gives the key's roles and permissions: backup needs `manage_backups`, restore `manage_backups` and `create_collections`, and managing users and permissions `create_roles`, `update_roles` or `assign_and_revoke_users`. Without RBAC nothing is known and everything stays enabled. Weaviate has no profiler. Nothing is written. |
| Redis before 7, KeyDB, users without `ACL DRYRUN` | Everything | Without `ACL DRYRUN` there is no way to ask; that command is an administration one. |
| Amazon Keyspaces, Amazon Neptune | Everything | IAM decides. |
| Neo4j Community, Memgraph Community | Create and drop databases | Those editions have a single database. |
| InfluxDB 2 | Almost everything, except with the operator token | The server hides the tokens and it is not possible to know which one is the user's own. |
| Azure Cosmos DB | Everything | A read-only key cannot be told apart from a read-write one without writing, and Entra ID roles are in the control plane. |
| DynamoDB | Backup and restore | There is no simulation of CreateBackup or RestoreTableFromBackup, and simulating an IAM policy requires IAM permissions of its own. |
| OrientDB | It is never disabled | A rejection on `/server` does not tell a database user from a server user without `server.info`. |
| Solr | Everything, if the user cannot read the rules (`security-read`) | Requests that match no rule are allowed: without seeing the rules, a missing permission proves nothing. |
| OpenSearch | Snapshots without `all_access` | It has no API to query one's own privileges. |
| CouchDB | Users for those who are not administrators | An ordinary user can still register users. |
| MongoDB through a compatible API (Cosmos DB for MongoDB) | Everything | They do not answer `connectionStatus` with privileges. |
| TDengine | Everything for those who are not superusers | In the test, the server let a user without SUPER or CREATEDB create and drop databases and users: those flags do not prove a rejection. |

### Tested against real servers

With an administrator user and a limited one: SQL Server, Oracle,
PostgreSQL, CockroachDB, H2, openGauss, Materialize, MySQL, MariaDB, TiDB,
StarRocks, ClickHouse, Firebird, Trino, Drill, Dremio OSS, etcd, Redis,
Valkey, Dragonfly, Cassandra, ScyllaDB, Neo4j (Enterprise and Community),
Memgraph Community, InfluxDB 1, 2 and 3 Core, IoTDB, TDengine, MongoDB,
FerretDB, Elasticsearch, OpenSearch, Solr, Qdrant (with an admin and a read-only
key), Chroma (its own server, whose only check is the probe above), Milvus (with an admin and a user with a limited role), Weaviate (with RBAC and a viewer key), CouchDB, Couchbase, OrientDB, the
Cosmos DB emulator and DynamoDB Local. SQLite and DuckDB were tested with real
files, including read-only files.

Implemented from the documentation, without a test server: SAP HANA,
Snowflake, BigQuery, Cloud Spanner, Aurora DSQL, Databricks, Athena, Dremio
Enterprise, Db2 LUW, SAP ASE, Redshift, RisingWave, CrateDB, YugabyteDB and
the other PostgreSQL derivatives, Aurora MySQL, Cloud SQL, Memgraph
Enterprise, InfluxDB 3 Enterprise, Amazon DocumentDB and Open Distro.

## Script execution

How it works: [`script-execution.md`](script-execution.md). All engines that
run text run the script statement by statement, with messages, errors with
code and line, and cancellation. The exceptions are these.

Tested against real servers: SQL Server, Babelfish, PostgreSQL, TimescaleDB,
YugabyteDB, CockroachDB, MySQL, MariaDB, TiDB, Oracle, SQLite, DuckDB,
Firebird, ClickHouse, Flight SQL (GizmoSQL), Drill, Phoenix, Trino, Dremio,
InfluxDB 1, MongoDB, Neo4j, Redis, Elasticsearch, Qdrant, Chroma, Milvus, ScyllaDB, Couchbase and the
Cloud Spanner emulator. Spanner and Phoenix are emulators or containers: their
error codes may differ from the real service.

Implemented from the documentation and tested only with unit and cut tests,
without a server: SAP HANA, ODBC (presets), libSQL, Aurora DSQL, Presto,
Snowflake, BigQuery, Databricks, Athena, InfluxDB 2 and 3, etcd, Cosmos DB,
CouchDB, OrientDB, ksqlDB and Manticore (its test container did not start
because of a busy port on the test machine; unit tests only).

### Send mode

| Engine | Mode | Reason |
|---|---|---|
| Snowflake, BigQuery, InfluxDB 2 (Flux) | All the text at once; "Continue on error" has no effect | The server runs the script as a single request. Snowflake Scripting and BigQuery blocks are split correctly. |
| Firebird | All the text at once | It accepts `SET TERM` and blocks without a terminator. `isql`'s own commands are skipped with a warning. |
| ODBC other than Teradata (generic ODBC, Informix and GBase SPL bodies, Exasol scripts ending in `/`, Netezza, NuoDB, IRIS…) | Split by `;` with the generic lexer | Those bodies need the "All the text at once" mode on the connection. |
| Db2 | A loose `BEGIN [ATOMIC] … END` block is cut at its first `;` | `CREATE TRIGGER` / `PROCEDURE … BEGIN … END` stay whole. For anonymous blocks you have to use `--#SET TERMINATOR`, which is what the Db2 client does without an alternate terminator. |
| Athena, InfluxDB 1 | One statement per request | Athena creates one execution per statement; InfluxDB 1.x loses the error reason of a statement that shares a request. |

### Named results

A comment above a statement names its result tab
([query-editor.md](query-editor.md#named-results)) on every engine. A
script of several statements is split into its named results where the app
runs the statements one by one, and where the engine runs the text whole but
numbers its statements and their place in the text itself (MongoDB, Redis,
Neo4j, Cassandra, Elasticsearch, Solr, Qdrant, Chroma, Milvus, Weaviate, HelixDB, CouchDB, Cosmos DB, DynamoDB, etcd, Firebird, SAP
HANA, KDB+ and the ODBC presets that send the text whole). On those, the
statements are the engine's own, so a MongoDB script without `;` or a Redis
script of one command per line splits too. Where the engine's splitter
keeps a comment as part of the statement (MongoDB's and Cypher's `//`,
Redis's and the consoles' `#`), the comment lines a statement starts with
name it.

| Engine | What is missing | Reason |
|---|---|---|
| Snowflake, BigQuery, InfluxDB 2 (Flux) | A script of several statements keeps its results in the run's tab (a failed statement's error, where the engine says which one it was, goes to that statement's tab); only a run of one statement takes its name | The server answers the whole text as one request, without saying which statement each result came from. |
| Engines whose plan runs the text whole | The plan of several statements isn't split | Same: the plan's results don't carry their statement. A plan of one statement takes its name. |
| SQL Server, Sybase (and the ODBC presets with `GO`) | A batch of several statements, a script without `GO` included, isn't split by name: its results stay in the run's tab | The batch is what runs, and its results come back as the batch's. **Run the statement at the cursor** and the lens run one statement of the batch, and that one takes its name. |

### Manual transactions

These offer Auto/Manual, Commit and Roll back: SQL Server, Babelfish,
PostgreSQL and derivatives, CockroachDB, MySQL, MariaDB, TiDB, OceanBase (and
Aurora and Cloud SQL MySQL), Oracle, SQLite, DuckDB, Flight SQL, Phoenix,
Trino, Spanner, Neo4j and Couchbase.

| Engine | What is missing | Reason |
|---|---|---|
| StarRocks, Manticore, GreptimeDB and other analytical MySQL variants | Manual transactions | The engine has no multi-statement transactions. |
| ClickHouse | Manual transactions | The engine has no multi-statement transactions (only an experimental feature, off by default). |
| Qdrant | Manual transactions | Qdrant has no transactions: every request applies on its own. |
| Chroma | Manual transactions | Chroma has no transactions: every request applies on its own and can't be undone. |
| Pinecone | Manual transactions | Pinecone has no transactions: every request applies on its own. |
| LanceDB | Manual transactions | LanceDB has no transactions: every statement makes its own version of the table. To go back: `RESTORE TABLE <table> TO VERSION <n>`. A script stops at the first error. |
| Faiss | Manual transactions | Faiss has no transactions: each command writes the index file whole. To go back, restore the index's backup. A script stops at the first error. |
| Milvus | Manual transactions | Milvus has no transactions: every request applies on its own. |
| Ahnlich, Ahnlich AI | Manual transactions | Ahnlich has no transactions: each command applies as it runs. |
| HelixDB | Manual transactions | Each native query, Cypher statement or SQL statement is a transaction that commits by itself. |
| Weaviate | Manual transactions | Weaviate has no transactions: every request applies when it arrives, and a batch that fails part of its objects keeps what it wrote. |
| Snowflake | A transaction left open at the end of the script is lost | There is one API session per execution. DBine warns if the script ends with an open transaction. |
| Spanner | `DDL` inside a transaction | Spanner does not support it; DBine rejects it with a message. |
| Oracle | "Failed" state | Oracle does not have it: a failed statement rolls back only itself and the transaction stays open. In the editor the mode starts at Auto because the connection has autocommit on. |
| MySQL, TiDB (autocommit off) | A `SELECT` leaves the transaction "open" | That is what the server reports (`SERVER_STATUS_IN_TRANS`). |
| Trino | After an error the transaction is left "failed" | The server aborts it and the following statements give `TRANSACTION_ALREADY_ABORTED` until it is rolled back. |
| SQL Server | A transaction that cannot be committed is rolled back at the end of the batch | The server does it (error 3998). |
| Power BI | Manual transactions | DAX queries have no transactions. |

The other engines do not offer Auto/Manual; the selector does not appear.

### `USE` and the tab's database

The tab follows the database change in all engines that have the concept.
Particulars:

| Engine | Behavior | Reason |
|---|---|---|
| Oracle | `ALTER SESSION SET CURRENT_SCHEMA` (also inside `EXECUTE IMMEDIATE`) acts as `USE` | Oracle changes schema, not database. |
| Databricks | `USE CATALOG` moves the tab; `USE SCHEMA` only changes the context (`Context: cat.schema`) | The tab shows the catalog. |
| Athena | `USE` is checked against the catalog's databases; an unknown one gives `SCHEMA_NOT_FOUND` | The engine does not validate `USE`. |
| InfluxDB 1 | `USE db[.rp]` can end at its line without `;`; it is checked with `SHOW DATABASES` / `SHOW RETENTION POLICIES` | It is InfluxQL syntax. |
| Redis | `SELECT n` switches to `db{n}`; inside `MULTI` the change happens at `EXEC`, and not if the `EXEC` fails, there is a `DISCARD` or `EXECABORT` | The server does not switch database until the transaction runs. |
| ODBC | Only in presets that have a database list | Hive, Teradata and similar do not have the concept. |
| Power BI | `USE` | A query reads one model, and the tab's database is the model: it is changed in the tab. |

### Cancel

They keep the session: all, except Oracle and Babelfish (see
[Cancel](script-execution.md#cancel)). In Elasticsearch, if a request ignores
the `_tasks` cancellation (for example, a cluster health wait), the
cancellation waits for that request to finish; the following ones do not run.

In Power BI neither query API has a cancel call: Cancel stops the tab at once (it aborts the request and any wait for a rate-limit slot) and the service finishes the query on its own.

### What is missing

| Engine | What is missing | Reason |
|---|---|---|
| All engines | SQLCMD mode, variables (`&var`, `:var`, `$(var)`), the editor's maximum time, client commands beyond `PROMPT` and `SHOW ERRORS` | Explicit pending item: they are not done. |
| PostgreSQL and derivatives | `COPY … FROM stdin` | Explicit pending item: the editor does not send data through the COPY channel (see below). |
| PostgreSQL and derivatives | Running the statement under the cursor splits with the dialect's lexer, not with psql's split | Explicit pending item: `split_for_ui` with `statements` uses the core lexer instead of the driver's `split_script`. Metacommands with apostrophes and `COPY` rows are not split psql-style in that run. |
| PostgreSQL and derivatives | A metacommand in the middle of an unclosed statement cuts the statement at that line | Explicit pending item: psql keeps the buffer and continues the statement after the metacommand. |
| PostgreSQL and derivatives | `SHOW` inside an open transaction does not report the column type; `RETURNING` does not report `rows_affected` (only the tag) | Explicit pending item. |
| Oracle | The line `select …;` followed by `/` runs once | Deliberate difference: SQL*Plus runs it twice because `/` re-runs the buffer. |
| Oracle | Cancelling without the `ALTER SYSTEM` privilege | The client has no interrupt call; without the privilege the cancellation is only recorded. |
| Oracle, engines with a plugin | SQL*Plus splitting in published builds | It arrives when the plugin host is republished; an older host answers `Unsupported` and the app splits with the dialect. |
| Oracle | A "Consistent" backup taken 1 to 5 seconds after a commit may lose those rows | `FLASHBACK_TIME` uses a coarse time-to-SCN map; the fix is to use `FLASHBACK_SCN`. Explicit pending item. |
| MySQL and family | Errors that are not syntax errors (for example 1054) point to the statement's first line | The server does not give the position. |
| Presto | `TABLE_NOT_FOUND` is located at the beginning of the statement | Presto does not report line or column. |
| Dremio | Errors carry no code | The REST API does not return it. |
| Spanner (emulator) | Some errors arrive as `failed to marshal error message` (`INTERNAL`) and a duplicate key error appears in the following statement | Emulator behavior; it was not tested against a real instance. |
| Qdrant | Cancelling a running request | Qdrant has no request-cancel API: stopping relies on closing the HTTP connection, and a `timeout` in the request can bound a search. |
| Pinecone | Cancelling a running request | Pinecone has no request-cancel API: stopping relies on closing the HTTP connection. |
| Milvus | Cancelling a running request | Milvus's REST API has no call to cancel a request, so nothing can be stopped from DBine. |
| Ahnlich, Ahnlich AI | Cancelling another client's command | The protocol has no call for it. A command DBine itself runs is cancelled by dropping its gRPC call, which stops it on the server. |
| HelixDB | Cancelling a running request | HelixDB can't cancel a query from another request: DBine cuts it by closing the connection, and the server cuts Cypher and SQL at 30 seconds. |
| Weaviate | Cancelling a running request | Weaviate doesn't list the requests it is serving or let them be cancelled, and has no sessions: each HTTP request is independent. |
| Redis | The error text keeps client prefixes (`ResponseError:`, `"WRONGTYPE":`) | Explicit pending item. |
| Redis, Elasticsearch, MongoDB | A syntax error that prevents splitting rejects the whole script before running anything | Explicit pending item: the lines before the error are not run. |
| Phoenix | An uncommitted `UPSERT` is not seen in a `COUNT` inside the transaction | Phoenix behavior with non-transactional tables. |
| Timeplus, Proton | Untested | The `dbine-test-proton` container was not started. |
| Firebird | The live test suite must run with `--test-threads=1` | The tests share one `test.fdb` and collide on concurrent DDL; it is not the driver's fault. |
| Power BI | `DEFINE` with several `EVALUATE`s answers one result each, in the unit's tab | See [Named results](#named-results). `executeQueries` takes one `EVALUATE` per request, so the driver sends the unit's `DEFINE` in front of each, stopping at the first error. |

### psql scripts in PostgreSQL and compatibles

The editor splits the script like psql, statement by statement. What psql
resolves on the client side does not reach the server:

| What | What DBine does | Reason |
|---|---|---|
| `\echo`, `\qecho`, `\warn` | Shows the text in the messages. | — |
| `\restrict` / `\unrestrict` (pg_dump) | They are skipped without a warning. | They only protect psql. |
| Other metacommands (`\set`, `\pset`, `\i`, `\gexec`…) | They are ignored with a warning; the script goes on. | DBine runs SQL only; there are no client variables or files. |
| `\connect` / `\c` | Error that stops the script. | The session does not change database: the rest would run in the wrong one. That database has to be opened in another tab. |
| `COPY … FROM stdin` | Error in that statement; its rows, up to the `\.` line, are not sent and the script continues with what comes after. | The editor does not send data through the COPY channel. To load them: Import data or `COPY … FROM 'file'` on the server. |

A metacommand ends at the end of its line, even if it has quotes or `;`, and
COPY rows end at their `\.` even if they have apostrophes or `;`, as in psql.
A line that starts with `\` inside a quoted text, a `$$ … $$` body or a
comment is part of that text.

## Run confirmations

How they work: [`script-execution.md`](script-execution.md#confirmations).

### Production confirmation by engine

What runs on a production database without asking; everything else asks.

- **SQL engines:** the read-only guard on each statement of the engine's
  own split, and on each statement of a T-SQL batch (a reserved T-SQL verb
  such as `ADD` or `OPEN` starts one, `;` or not). `EXEC` / `CALL`, PL/SQL
  blocks (as a whole) and SQL*Plus commands other than `SHOW`, `PROMPT`,
  `REMARK` and its settings ask. A function called in a `SELECT` doesn't,
  nor does, in its own complete form, a variable declaration, a session
  `SET` from the allow-list (not `SET GLOBAL`, `PERSIST`, `PASSWORD`,
  `DEFAULT ROLE`, `GENERATOR`, `INTEGRITY` or `STATEMENT … FOR`), control
  flow or a T-SQL cursor step that hides no write.
- **Apache Cassandra, ScyllaDB, Amazon Keyspaces (CQL):** `SELECT`, `USE`,
  `DESCRIBE` and `LIST`, and the cqlsh commands (`CONSISTENCY`, `PAGING`…).
  `BEGIN BATCH` asks.
- **Power BI (DAX):** `EVALUATE` and `DEFINE` queries.
- **MongoDB, FerretDB, Amazon DocumentDB:** what read-only mode allows:
  `find`, `findOne`, `aggregate` without `$out` or `$merge`, the counts,
  `distinct`, `explain`, `getIndexes` and the other reads, plus `use` and
  `show`.
- **Redis, Valkey, Dragonfly:** the commands the read-only mode's list
  allows, plus those the server's command table flags `readonly` (module
  commands among them). `COMMAND` is read once per session, never inside an
  open `MULTI` (it would be queued into the user's transaction); without it,
  the list alone. The flag only adds reads: servers don't flag every read
  `readonly` (`INFO`, `PING`, `CONFIG GET`, `FUNCTION LIST`…). `MULTI`,
  `EXEC`, `DISCARD`, `WATCH` and `UNWATCH` never ask; each queued command
  asks on its own.
- **etcd:** `get`, `lease timetolive`, `lease list`, `member list`,
  `endpoint status`, `alarm list`, `user list` / `get`, `role list` / `get`,
  `auth status` and `snapshot save`.
- **KDB+:** only what read-only mode runs without `reval`: DBine's browses
  of a table or variable and the system commands that show something (`\v`,
  `\f`, `\a`, `\b`, `\w`…). Any other q statement asks, since a writable
  connection runs it without `reval`.
- **Ahnlich, Ahnlich AI:** `PING`, `INFOSERVER`, `LISTCLIENTS`, `LISTSTORES`,
  `LISTSTOREENTRIES`, `GETSTORE`, `GETKEY`, `GETPRED` and `GETSIMN`. A
  statement that doesn't parse asks.
- **Neo4j, Memgraph, Amazon Neptune:** Cypher without a writing clause or
  procedure (`CREATE`, `MERGE`, `SET`, `DELETE`, `REMOVE`, `LOAD CSV`,
  procedures that write…), and the client commands (`:use`, `:begin`,
  `:commit`…).
- **InfluxDB 1 (InfluxQL):** `SELECT` without `INTO`, `SHOW`, `EXPLAIN` and
  `USE`.
- **InfluxDB 2 (Flux):** a script with no writing call (`to`, `wideTo`,
  `http.post`, `delete`…). A Flux script runs whole, so one with a writing
  call asks as a whole.
- **Elasticsearch, OpenSearch, Open Distro for Elasticsearch:** `GET` and
  `HEAD`, `POST` to the read endpoints (`_search`, `_count`, `_msearch`,
  `_mget`, `_field_caps`, `_validate`, `_explain`, `_async_search`), and SQL
  that reads (`SELECT`, `SHOW`, `DESCRIBE`, `EXPLAIN`), in the console or in
  a `_sql` request. OpenSearch's SQL `DELETE` asks, and a read-only
  connection refuses it.
- **Apache Solr:** the search handlers (`select`, `query`, `get`, `terms`,
  `suggest`, `export`, `sql`…), the admin actions that only read (`luke`,
  `ping`, `system`, cores `STATUS`…), and SQL.
- **Qdrant:** `GET`, and `POST` to the endpoints that search, count or fetch
  points (`/points/query`, `/points/scroll`, `/points/count`…).
- **Chroma:** `GET`, and `POST` to a collection's `get`, `query` and
  `search`, on the path Chroma gets for the connection's tenant and
  database.
- **Milvus:** `POST` to the REST v2 endpoints that list, describe, query, get
  or search.
- **Pinecone:** `GET`, and `POST` to `query`, `describe_index_stats`,
  `vectors/fetch_by_metadata` and the records search.
- **CouchDB:** `GET` and `HEAD`, Mango queries, and `POST` to `_find`,
  `_all_docs`, views and `_explain`.
- **Faiss:** `list`, `info`, `search`, `range_search`, `reconstruct` and
  `reconstruct_n`.
- **Weaviate:** `SEARCH` and `AGGREGATE`, GraphQL documents that only query,
  and REST requests that only read.
- **HelixDB:** the health endpoints and native queries whose `request_type`
  and batch are both a read. Cypher and SQL ask, because telling a read needs
  the server's explain.

### Engines where DROP and TRUNCATE don't ask

Their console has no `DROP` or `TRUNCATE` statement; their deleting commands
(`drop()`, `FLUSHDB`, `DELETE /<index>`…) ask on production connections:
MongoDB, FerretDB, Amazon DocumentDB, Redis, Valkey, Dragonfly,
Elasticsearch, OpenSearch, Open Distro for Elasticsearch, Apache Solr,
CouchDB, etcd, KDB+, Neo4j, Memgraph, Amazon Neptune, HelixDB,
InfluxDB 2 (Flux), Power BI, Qdrant, Chroma, Milvus, Pinecone, Faiss,
Weaviate, Ahnlich and Ahnlich AI.

## Index usage

When a table is expanded, the explorer marks the primary key columns (key)
and the foreign key columns (link, with the table and column they point to)
and adds the **Indexes** folder: each index with its type (PK, UNIQUE,
CLUSTERED, NC, COLUMNSTORE…) and what share of the table's reads goes
through it, or **unused** in red when it is written to but nobody reads it.
Clicking an index or right click on the table › **Indexes…** opens the tab
with the detail (key and INCLUDE columns, filter, size, seeks, scans,
lookups, updates, percentage of reads, writes per read and latest
accesses). **Compare schemas** shows each index's usage on each side, read
on its own connection. The contract is in
`crates/dbine-driver/src/index_usage.rs` (`Driver::supports_index_usage` and
`Session::index_usage`); the derived numbers are computed there, in
`IndexUsageReport::derive`.

- **Reads** = seeks + scans + lookups.
- **% reads** = the index's reads over those of all the table's indexes
  (empty if the table had no reads).
- **Seek health** (`seek_scan_split`): only where the engine separates point
  lookups from scans. Seeks over seeks + scans: green from 0.8, yellow from
  0.5, red below (a columnstore is never red). Where the engine has a single
  counter ("used N times"), it goes in seeks, the color is neutral and the
  small-table warning is not shown.
- **Writes** (`writes_counted`): where the engine does not count them per
  index, the tab shows a dash (unknown, not 0), there are no writes per read
  and no index comes out "unused": one without reads stays at 0 %.
- **Unused** = no reads and some writes, only with counters and counted
  writes.
- **Since when** (`since`): the tab says "Statistics since …" with the date
  the engine gives, or "since the last server restart" if it does not give
  one.
- Without counters (`stats_available` false: the engine does not have them
  or the user cannot read them) the indexes are listed anyway, with a
  warning that says why.

In the table, "—" in health and writes means the engine has no usage
counters. "Live" is against a real server or emulator (`dbine-test-*`
containers or local files); the detail of each test is in "Tested against
real servers", at the end of this section.

| Engine | Indexes | Counters | Since when | Seek health | Writes | Permissions | Live | Notes |
|---|---|---|---|---|---|---|---|---|
| SQL Server | `sys.indexes`, `sys.index_columns` | `sys.dm_db_index_usage_stats` (LEFT JOIN: never-used indexes stay at zero): `user_seeks`, `user_scans`, `user_lookups`, `user_updates` and the latest accesses | `sqlserver_start_time` | Yes | Yes | VIEW SERVER STATE (VIEW SERVER PERFORMANCE STATE since 2022); without that, no counters and the warning says so | Yes (2022) | Size from `sys.dm_db_partition_stats`. Heaps (`index_id` 0) are not listed: they are the table, not an index, and their reads do not count in the percentage. |
| Azure SQL Database | Same | Same | `sqlserver_start_time` if the database allows reading `sys.dm_os_sys_info`; otherwise "since the last restart" | Yes | Yes | VIEW DATABASE STATE | No | Counters also reset on a failover. |
| Babelfish | `sys.indexes`, `sys.index_columns` | It has no `sys.dm_db_index_usage_stats`: no counters, with a warning | — | — | — | — | Yes | — |
| PostgreSQL (and AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, KingbaseES) | `pg_index` (PK included, DESC from `indoption`, INCLUDE, `indpred` filter); type = access method (BTREE, GIN, BRIN…); foreign keys from `pg_constraint` | `pg_stat_all_indexes.idx_scan` to seeks; `last_idx_scan` (16+) to the last read; writes = the table's `n_tup_ins + n_tup_upd - n_tup_hot_upd`, equal for all its indexes (every insert and every non-HOT update writes to each index; PostgreSQL does not count them per index). A partial index does not receive the table's writes (it is not known how many rows meet its filter): it stays without writes, never "unused", and the warning says so | `stats_reset` of `pg_stat_database`; if they were never reset, the warning says they run since the database was created | No | Yes (the table's) | None: statistics are readable by any user; if denied, no counters and the warning suggests `pg_read_all_stats` | Yes (16) | Partitioned tables add up the counters and size of their partitions (`pg_partition_tree`, 12+). The table's `seq_scan`s are not an index's reads: the warning says how many there were. Size from `pg_relation_size`. |
| TimescaleDB | Same | Same; in a hypertable each index adds up those of its chunks (the chunk's index with the same definition) | Same | No | Yes (the table's) | Same | Yes | — |
| YugabyteDB | Same | `idx_scan` of the node the session is connected to, not of the cluster | — (counters live in memory) | No | No | Same | Yes | No size. The warning says the numbers are from the node. |
| CockroachDB | `pg_index` (the `prefix` and `inverted` methods of 26.x are shown as BTREE and GIN, as in PostgreSQL, in the explorer, the comparison and index usage) | `crdb_internal.index_usage_statistics`: `total_reads` to seeks and `last_read`, for the whole cluster, joined with `crdb_internal.table_indexes` | — | No | No | Turns on `allow_unsafe_internals` only for that read; if the server denies it, no counters with a warning | Yes | No size. |
| Greenplum, Apache Cloudberry, Greengage | `pg_index` | `gp_stat_all_indexes_summary` (Greenplum 7) or `pg_stat_all_indexes`, which in Cloudberry already adds up the segments (each query counts one scan per segment serving it); writes from `gp_stat_all_tables_summary` or `pg_stat_all_tables`, like PostgreSQL | The coordinator's `stats_reset` | No | Yes (the table's) | Like PostgreSQL | Cloudberry yes; Greenplum 7 and Greengage no | Greenplum 6 only has the coordinator's statistics, which do not see the segments' reads: no counters, with a warning. |
| openGauss | `pg_index` | Like PostgreSQL (without `last_idx_scan` or `pg_partition_tree` partitions) | `stats_reset` | No | Yes (the table's) | Like PostgreSQL | Yes | — |
| Materialize, Yellowbrick | `pg_index` | They do not count usage: no counters, with a warning | — | — | — | — | Materialize yes; Yellowbrick no | Materialize has no primary or foreign keys; Yellowbrick has no secondary indexes. |
| RisingWave, CrateDB, H2 | From the table structure (`information_schema`, `pg_indexes`, SHOW CREATE TABLE in CrateDB): the PK and indexes | No counters, with a warning | — | — | — | — | Yes | CrateDB indexes every column on its own: the PK and full-text indexes are shown. H2 shows its foreign keys. |
| Amazon Redshift | It has no indexes (it sorts and distributes with SORTKEY and DISTKEY): the folder stays empty, with a warning | — | — | — | — | — | No | Foreign keys (informational) mark their columns. |
| Amazon Aurora DSQL | `pg_index` (PK included, DESC, INCLUDE, filter) | It has no usage statistics: no counters, with a warning | — | — | — | — | Against PostgreSQL (`dbine-test-dsqlpg`), not against DSQL | It has no foreign keys. |
| Oracle (and Autonomous Database) | `ALL_INDEXES`, `ALL_IND_COLUMNS`, `ALL_IND_EXPRESSIONS` (function columns and DESC), PK from `ALL_CONSTRAINTS`; without LOB indexes; invisible ones carry `INVISIBLE` in the type | `DBA_INDEX_USAGE` (12.2+): `TOTAL_ACCESS_COUNT` to seeks, `LAST_USED` to the last read (the time of the flush that recorded the access, not of the access); writes = "db block changes" of the index segments in `V$SEGSTAT` (blocks, not rows, since the instance started). Reads are kept across restarts and writes start from zero at each startup; the warning says so | — (Oracle does not say since when it counts); with MONITORING USAGE, the oldest `START_MONITORING` | No | Yes (without access to `V$SEGSTAT`, no) | SELECT_CATALOG_ROLE or SELECT ANY DICTIONARY; without that (or before 12.2), if all the indexes of an own table have `MONITORING USAGE`, only whether each one was used (`USER_OBJECT_USAGE`); otherwise no counters and the warning names the privilege | Yes (23ai Free) | Oracle counts by sampling and flushes to `DBA_INDEX_USAGE` every 15 minutes: the warning shows the last flush and warns that, until the next one, a newly created or newly used index has writes and 0 reads (it looks unused), and that one that is used little may not enter the sampling. Size from `DBA_SEGMENTS`, or from `USER_SEGMENTS` when the indexes belong to the user (an index with no segment yet shows as 0 KB); without `DBA_SEGMENTS`, those of another schema have no size (unknown, not 0 KB). There is no INCLUDE or filtered indexes. |
| Google Cloud Spanner | `INFORMATION_SCHEMA.INDEXES` / `INDEX_COLUMNS`: the primary key (the table is stored in its order), secondary ones (UNIQUE, NULL_FILTERED, `STORING` as included, `WHERE` filter), search and vector ones; without those Spanner manages for foreign keys | `SPANNER_SYS.TABLE_OPERATIONS_STATS_HOUR` (one row per table and per index, 30 days): reads (seeks) = sum of `READ_QUERY_COUNT`; writes = `WRITE_COUNT + DELETE_COUNT`. The primary key takes the table's; an index with no rows stays at zero | The oldest `INTERVAL_END` minus one hour (UTC) | No | Yes | `spanner.databases.select` (with fine-grained access control, the `spanner_sys_reader` role); without that, in the emulator or while the hourly table has no data, no counters and the warning names the permission | Emulator (without `SPANNER_SYS`: only indexes, keys and the warning) | Size: `USED_BYTES` of the last hour in `SPANNER_SYS.TABLE_SIZES_STATS_1HOUR`. Foreign keys from `REFERENTIAL_CONSTRAINTS`. **Drop index** generates `DROP INDEX` (or `DROP SEARCH/VECTOR INDEX`). |
| BigQuery | Search indexes (one per table) and vector indexes (one per column), from `SEARCH_INDEXES` / `VECTOR_INDEXES` (columns, `STORING`, status if not active) | Reads (seeks) = queries of the last 180 days that used the index according to the region's `INFORMATION_SCHEMA.JOBS` (`FULLY_USED` or `PARTIALLY_USED`, without those that say they did not use this table's index). Usage is recorded per query, not per table: the number is a maximum and the warning says so | The start of the 180-day window | No | No | `bigquery.jobs.listAll`; without it, `JOBS_BY_USER` (only your own queries) with a warning; with neither, no counters | No (unit tests only; the emulator does not have these views) | Reading `JOBS` is a billed query and runs every time the **Indexes** folder of a table with indexes is opened; the warning says so. With more than one vector index the job does not say which one it used: no counters. Size `total_storage_bytes`; last write, the last refresh. The primary key (not enforced) is not listed; foreign keys come from `tables.get`. |
| Snowflake | Hybrid tables: `SHOW INDEXES IN TABLE` (the primary key's, those of unique and foreign keys and secondary ones with `INCLUDE`). Standard tables have no indexes: the folder stays empty, with a warning | There are no per-index counters (`ACCESS_HISTORY` is per column) | — | — | — | — | No (unit tests only) | Foreign keys from `SHOW IMPORTED KEYS IN TABLE`. Hybrid table indexes do not yet enter the schema comparison, so **Drop index** does not find them: they are dropped with `DROP INDEX table.index`. |
| Databricks (and Azure Databricks) | It has no secondary indexes (per-file statistics, clustering, Z-order): the folder stays empty, with a warning | — | — | — | — | — | No (unit tests only) | Only Unity Catalog foreign keys (`information_schema`, informational) for the icons; without Unity Catalog there are none. |
| Dremio | It has no indexes: the table's **reflections** are listed (`sys.reflections`): RAW or AGGREGATION type (with the status if it cannot accelerate), columns or dimensions as key and measures as included | Reads (seeks) = `accelerated_count`, the queries the reflection accelerated | — (Dremio does not say since when it counts) | No | No (refreshes are not counted) | In Dremio Enterprise, VIEW REFLECTION to read `sys.reflections` | Yes (OSS) | Size `current_footprint_bytes`; last write, the last refresh. Reflections enter the schema comparison as table indexes (in a conversion to another engine they are omitted with a warning): **Drop index** generates `ALTER TABLE … DROP REFLECTION` and the sync creates or rebuilds them. No keys. |
| MongoDB (and Amazon DocumentDB) | `listIndexes`: `_id_` (or a clustered collection's index) as primary key, keys with DESC, type (BTREE, TEXT, 2DSPHERE, HASHED, WILDCARD; TTL, SPARSE, HIDDEN), `partialFilterExpression` as filter | `$indexStats`: `accesses.ops` to seeks; in a sharded collection the shards are added up. MongoDB does not count writes per index (only collection operations, which would include those from before the index was created and those of documents a partial index does not cover): they are not shown and the warning says so | The oldest `accesses.since` (server start or index creation) | No | No | The indexStats action (clusterMonitor role, or dbAdmin on the database) and collStats; without it, no counters and the warning names the role | MongoDB yes; DocumentDB no | Size from `storageStats.indexSizes`. No foreign keys. **Drop index** generates `dropIndex`. |
| FerretDB | Same | It answers `$indexStats` with everything at zero: no counters, with a warning | — | — | — | — | Yes | Size from `collStats`. **Drop index** works (FerretDB answers `ok: true` instead of `1`, and the driver accepts it). |
| Neo4j | `SHOW INDEXES` of the label or relationship type; those backing a constraint carry the constraint's name (KEY = primary key, UNIQUENESS = unique); without the LOOKUP ones, which are for all labels | Neo4j 5: `readCount` to seeks and `lastRead` to the last read (it flushes them every few seconds and counts each insert's uniqueness check as a read). Neo4j 4 has no `readCount`: no counters | The oldest `trackedSince` | No | No | SHOW INDEX (Enterprise with RBAC); without it, only the constraints' indexes (`SHOW CONSTRAINTS`), no counters, and the warning names the privilege | Yes (Community and Enterprise) | No size or foreign keys. **Drop index** generates `DROP INDEX` or `DROP CONSTRAINT`. |
| Memgraph | `SHOW INDEX INFO` and unique constraints | It does not count usage: no counters, with a warning | — | — | — | — | Yes | **Drop index** generates `DROP INDEX ON :Label(property)`. |
| Couchbase | `system:indexes` (GSI): `#primary` as primary key (on `meta().id`), keys, the `WHERE` condition as filter, partitioning in the type | Index service statistics from the cluster manager (`/pools/default/stats/range`, sampled every few seconds): `index_num_requests` to seeks and `index_disk_size` to size; the last read, from `last_known_scan_time` when the indexer published it. Its only write counter (`index_num_docs_indexed`) includes the documents of the initial build: it is not shown and the warning says so | The start of the index node that started last (its `uptime`) | No | No | External Stats Reader (or an administration role); without it, no counters and with a warning | Yes | No foreign keys or unique indexes; search (FTS) indexes are not listed. **Drop index** generates `DROP INDEX`. |
| Apache Cassandra, ScyllaDB | The primary key (partition, then clustering, with DESC) and `system_schema.indexes` (secondary, SAI, SASI, with their target: the column, `keys(…)`, `values(…)`, `full(…)`) | They do not count usage per index: no counters, with a warning | — | — | — | — | Yes | No foreign keys. **Drop index** generates `DROP INDEX`. |
| Amazon Keyspaces | Only the primary key | Same | — | — | — | — | No | It has no secondary indexes. |
| Azure Cosmos DB | The key (`id` with the partition key), the included paths of the indexing policy (range, with excluded ones as filter), unique keys, composite indexes and spatial, full-text and vector ones | There are no per-index counters (index metrics are per query): no counters, with a warning | — | — | — | — | No (unit tests only) | No size or foreign keys. **Drop index** is not possible: the indexing policy cannot be changed from a script (the sync warns about it); it is changed in the Azure portal or with the CLI. |
| CouchDB | In `_all_docs`: the `_id` index as primary key and Mango indexes (`GET _index`, json or text, DESC, `partial_filter_selector` as filter) | It does not count usage per index: no counters, with a warning | — | — | — | — | Yes | Size from `_design/…/_info` when the design document has only that index. **Drop index** generates `DELETE _index/<name>`, a driver extension that looks up the design document when run. |
| OrientDB | The class's indexes, from the database metadata (UNIQUE, NOTUNIQUE, FULLTEXT, hash, Lucene…) | It does not count usage per index: no counters, with a warning | — | — | — | — | Yes | Records are located by `@rid`, which is not an index: there is no primary key entry. LINK properties with a linked class are the foreign keys. **Drop index** generates `DROP INDEX`. |
| Qdrant | The `id` (primary key), the payload indexes (type and parameters), per dense vector its HNSW index (metric, `m`, `ef_construct`, `full_scan_threshold`, `on_disk`, quantization) and per sparse vector its inverted index | It counts no use per index: no counters, with a warning | — | — | — | — | Yes (1.20.2) | The note gives the points covered by each indexed field and the vectors in an HNSW index against the total. |
| Chroma | The record `id` (primary key), the document's full-text index, each metadata key's inverted index by value type (one turned off is listed as disabled), a sparse vector's index (on an existing Chroma Cloud collection) and the embedding's vector index (HNSW, or SPANN on an existing Chroma Cloud collection) with its space and parameters | It counts no use per index: no counters, with a warning | — | — | — | — | Yes (1.4.4) | On Chroma Cloud the note adds how many writes the indexes have taken in (`indexing_status`, untested there). |
| LanceDB | Each vector, scalar and full-text index of a table, with its columns, its size on disk, the pieces it is in and, for a vector index, its algorithm, metric and parameters | It counts no use per index: no counters, with a warning. The report says how many rows each index covers and how many it doesn't yet (rows added after it was built, which a search reads apart until `OPTIMIZE … INDEX`) | — | — | — | — | Yes (local folder) | **Drop index** generates `DROP INDEX … ON …`. |
| Faiss | The index itself: its class, vectors, dimension, size on disk and, for an IVF, its lists (how many a search checks, the biggest, the empty ones) or, for an HNSW, its graph (`M`, levels, `efSearch`) | None: Faiss counts no searches (the report says so) | — | — | — | — | Yes (local folder) | There is no index to drop: the table is the index file. |
| Milvus | The primary key (Milvus always indexes it) and each index of the collection, with its type, and for a vector its metric and build parameters | It counts no use per index: no counters, with a warning | — | — | — | — | Yes (2.6.27) | The note gives each index's build: indexed, total and pending rows, its state and why it failed. |
| Ahnlich | `key` (the vector every entry is keyed by: the primary key), each predicate index, and the `kdtree` and `hnsw` indexes with their distance and settings | Ahnlich counts no use per index: no counters, with a warning | — | — | — | — | Yes | The note gives the store's entries and size. |
| Ahnlich AI | The same, of the store the proxy keeps behind it | No counters, as the DB | — | — | — | — | Yes | The same note. |
| HelixDB | The label's vector, equality, range, text and tenant indexes, found by probing each property | It counts no use per index: no counters. The diagnostics' missing indexes are added | — | — | — | — | Yes (v0.0.19) | Edge equality and range indexes can't be found: no plan shows them. |
| Weaviate | The object id (the primary key), each property's inverted indexes (filterable, searchable with its tokenization, range), the collection-wide ones (timestamps, null state, property length) and, per vector, its index (HNSW, flat or dynamic, distance, build settings, compression or none) | It counts no use per index: no counters, with a warning | — | — | — | — | Yes (1.41) | The state is each shard's: its objects, its vector index status (`READY`, `INDEXING`, `READONLY`), the vectors waiting for the index and whether it is compressed. |
| Amazon DynamoDB | The primary key (partition and sort, with the table's size), GSIs and LSIs with their projection (`INCLUDE` as included columns, `KEYS_ONLY` in the type) and their size | It does not count reads per index (the capacity consumed per GSI is in CloudWatch): no counters, with a warning | — | — | — | — | DynamoDB Local | No foreign keys. **Drop index** drops a GSI; an LSI is not dropped without recreating the table (the sync warns about it). |
| SQLite, libSQL / Turso | The same catalog read as **Compare schemas** (`pragma_index_list`, `pragma_index_xinfo`): the primary key (`ROWID` if it is an `INTEGER PRIMARY KEY`, `CLUSTERED` in a `WITHOUT ROWID` table, otherwise its automatic index), indexes with DESC, expressions and partial filter, and those of UNIQUE constraints with the name the sync uses | SQLite does not count index usage: no counters, with a warning | — | — | — | — | Yes (local file and libSQL server) | Size from `dbstat` (pages × page size) where the build has it. Foreign keys from `pragma_foreign_key_list`. **Drop index** generates `DROP INDEX` (a table UNIQUE is rebuilt). |
| DuckDB | `duckdb_constraints()` and `duckdb_indexes()`: the primary key, UNIQUEs and `CREATE INDEX`es, all ART | It neither counts index usage nor reports its size: no counters, with a warning (the plan shows `INDEX_SCAN` when one is used) | — | — | — | — | Yes (local file) | Foreign keys from `duckdb_constraints()`. **Drop index** generates `DROP INDEX`. |
| Firebird | `RDB$INDICES`, `RDB$INDEX_SEGMENTS`, `RDB$RELATION_CONSTRAINTS`: type `ASC`/`DESC`, `COMPUTED` for expression ones and `INACTIVE` for deactivated ones; filter of partial ones (Firebird 5) | It does not count usage per index (`MON$RECORD_STATS.MON$RECORD_IDX_READS` is per table): no counters, with a warning | — | — | — | — | Yes (Firebird 5) | No size (only `gstat` reports it). Named foreign keys. **Drop index** generates `DROP INDEX`. |
| SAP HANA | The **Compare schemas** read reduced to the table (`SYS.INDEXES`, `SYS.INDEX_COLUMNS`, `SYS.FULLTEXT_INDEXES`, `SYS.CONSTRAINTS`); type = `INDEX_TYPE` (CPBTREE, BTREE, INVERTED VALUE/HASH/INDIVIDUAL) or FULLTEXT | There are no per-index usage counters: no counters, with a warning | — | — | — | — | No (there is no container) | Size from `M_RS_INDEXES` (row store table indexes; in column store they live in the columns' dictionaries). Foreign keys from `SYS.REFERENTIAL_CONSTRAINTS`. **Drop index** generates `DROP INDEX` (or `DROP FULLTEXT INDEX`). |
| ClickHouse | The primary key (MergeTree's sparse index, type SPARSE, not unique), skip indexes (minmax, set, bloom_filter…, with their GRANULARITY) and projections | It does not count usage per index (how many granules each one discards comes from `EXPLAIN indexes = 1`, per query): no counters, with a warning | — | — | — | — | Yes | Size: `primary_key_bytes_in_memory` from `system.parts`, `data_compressed_bytes` from `system.data_skipping_indices` and `bytes_on_disk` from `system.projection_parts` (active parts). No foreign keys. **Drop index** generates `ALTER TABLE … DROP INDEX` (or `DROP PROJECTION`). |
| Timeplus Proton | Same (the same system tables; in an append-type stream the sort key is not a primary key and is not listed) | Same; the warning names Timeplus Proton | — | — | — | — | Yes (`dbine-test-proton`) | Same. |
| Apache Phoenix | `SYSTEM.CATALOG`: the row key (ROW KEY) and GLOBAL and LOCAL indexes, with DESC and covered columns (`INCLUDE`) | It does not count usage per index: no counters, with a warning | — | — | — | — | Yes | No size (it lives in HBase) or foreign keys. **Drop index** generates `DROP INDEX`, and the sync recreates it with its DESC. |
| Flight SQL | With DuckDB behind (GizmoSQL): `duckdb_constraints()` and `duckdb_indexes()` through SQL. With another engine: the primary key and foreign keys from `GetPrimaryKeys` and `GetImportedKeys`, if the server answers them | No counters, with a warning | — | — | — | — | GizmoSQL yes; other servers no | Flight SQL has no index commands: Dremio and DataFusion (InfluxDB 3) are left with the key, if they report it. It has no schema sync, so **Drop index** does not appear: it is dropped with `DROP INDEX` in a query. |
| Db2 (LUW, through ODBC) | `SQLStatistics`, `SQLPrimaryKeys` and `SQLForeignKeys` of the table, with the INCLUDE columns from `SYSCAT.INDEXCOLUSE` | `MON_GET_INDEX` (LEFT JOIN from `SYSCAT.INDEXES`: unused ones stay at zero): `INDEX_SCANS` to seeks, writes = `KEY_UPDATES` + `INCLUDE_COL_UPDATES` (inserts do not count), last read = `SYSCAT.INDEXES.LASTUSED` (date) | `DB_CONN_TIME` of `MON_GET_DATABASE` (database activation) | No | Yes | EXECUTE on `MON_GET_INDEX` (or SQLADM, DBADM, DATAACCESS); without that, no counters and the warning names the privilege | No (unit tests only) | No size. |
| Db2 for i (ODBC) | Same | `QSYS2.SYSINDEXSTAT`: `QUERY_USE_COUNT` to seeks and `LAST_QUERY_USE` | — | No | No | Read of `QSYS2.SYSINDEXSTAT`; if denied, no counters with a warning | No (unit tests only) | — |
| Sybase ASE (ODBC) | Same | `master..monOpenObjectActivity`: `UsedCount` to seeks, rows inserted + deleted + updated to writes, `LastUsedDate` | — (it counts while the object descriptor is open) | No | Yes | mon_role and the "enable monitoring" and "per object statistics active" options; without that, no counters and the warning says so | No (unit tests only) | — |
| Db2 for z/OS, Informix, GBase 8s, Teradata, SQL Anywhere, Altibase, CUBRID, Dameng, Mimer, Ingres, IRIS and Caché, OpenEdge, MonetDB, Virtuoso, MaxDB, Zen, NuoDB, Ocient, Ignite, Machbase, Access, dBase and generic ODBC | From the table's ODBC catalog | They do not expose per-index counters through SQL: no counters, with a warning | — | — | — | — | The generic preset yes (through the SQL Server ODBC driver); the others no | Candidates: Teradata with object DBQL (`DBC.DBQLObjTbl`, if enabled), Informix with `sysmaster:sysptprof` (per partition), Db2 for z/OS with `SYSINDEXSPACESTATS.LASTUSED` (the date only). **Drop index** with each engine's sync script. |
| Vertica, Exasol, Netezza (ODBC) | Without user-defined indexes (projections, automatic indexes, zone maps): the primary key as a constraint (CONSTRAINT) | — | — | — | — | — | No | Foreign keys (informational) mark their columns. |
| MySQL (and Aurora MySQL, Cloud SQL para MySQL) | `SHOW INDEX` (PK included, `col(n)` prefixes, expressions, DESC); foreign keys from `KEY_COLUMN_USAGE` | `performance_schema.table_io_waits_summary_by_index_usage`: `COUNT_FETCH` (rows read through the index) to seeks; rows read without an index (table scans) to the primary key's scans in InnoDB, where the table is its clustered index; writes = the table's (`COUNT_INSERT + COUNT_UPDATE + COUNT_DELETE`: inserts are not attributed to any index) | Server start (`Uptime`); the warning clarifies that it holds unless the statistics were reset or enabled later | No | Yes (the table's) | SELECT on performance_schema; with `performance_schema = OFF`, the `wait/io/table/sql/handler` instrument off or without the permission, no counters and the warning says why | Yes (8.4) | "Unused" is equivalent to `sys.schema_unused_indexes`. Size from `mysql.innodb_index_stats` (pages × `innodb_page_size`, partitions added up, according to the last ANALYZE) if the user can read it. A TRUNCATE of the performance_schema table resets the counters. |
| MariaDB | Same | With `userstat = 1`: `information_schema.INDEX_STATISTICS` (`ROWS_READ` to seeks) and `TABLE_STATISTICS` (`ROWS_CHANGED` to writes; its `ROWS_READ` minus what was read through indexes, to the primary key's scans in InnoDB). Otherwise, performance_schema, like MySQL | Same | No | Yes (the table's) | The `userstat` views in information_schema; performance_schema like MySQL | Yes (11.8) | performance_schema comes off by default: without `userstat` or performance_schema the warning says how to enable them (`SET GLOBAL userstat = 1` does not require a restart). `FLUSH INDEX_STATISTICS` resets the counters. |
| TiDB | `SHOW INDEX` | 8.0+: `CLUSTER_TIDB_INDEX_USAGE` (summed across instances; `TIDB_INDEX_USAGE` if it fails): queries that read less than 10 % of the table's rows to seeks, the rest to scans; `LAST_ACCESS_TIME` to the last read; writes = `mysql.stats_meta.modify_count` (rows modified since the last ANALYZE) | Instance start (`Uptime`) | Yes | Yes (without SELECT on `mysql.stats_meta`, no, and the warning says so) | SELECT on `mysql.stats_meta` for writes | Yes (7.5 and 8.5) | The clustered primary key is the row identifier: TiDB does not count it and it stays at zero (never "unused"). It only counts on tables with statistics. Before 8.0, no counters with a warning. It does not keep `DESC`. No size. |
| OceanBase (MySQL mode) | `SHOW INDEX` | `oceanbase.DBA_INDEX_USAGE` (4.x; joined with `DBA_OBJECTS` by the internal name `__idx_<table id>_<index>`): `TOTAL_ACCESS_COUNT` to seeks, `LAST_USED` to the last read; writes from `DBA_TAB_MODIFICATIONS` (since the last statistics) | — (counters persist across restarts) | No | Yes (if `DBA_TAB_MODIFICATIONS` is denied, no) | SELECT on the `oceanbase` database; with `_iut_enable` off or without the permission, a warning | Yes (4.4.2) | It counts by sampling except with `_iut_stat_collection_type = 'ALL'` and flushes to the view in the background: in 4.4.2 no access appeared in 40 minutes, so the name join is verified against the view's definition, not with data. `DBA_TAB_MODIFICATIONS` arrives late and in 4.4 does not count UPDATEs. The primary key is not counted: it stays at zero, never "unused". |
| SingleStore, StarRocks, Apache Doris, VeloDB, Databend, GreptimeDB | `SHOW INDEX` (Databend: `system.indexes`); GreptimeDB lists its PRIMARY and TIME INDEX | They do not count index usage: no counters, with a warning | — | — | — | — | GreptimeDB yes; the rest no | In StarRocks and Doris the sort key is not an index: bitmap, N-gram and inverted ones are listed. |

### Engines without index usage

The **Indexes** folder and tab do not appear (`supports_index_usage` is
false) where there are no indexes to show:

- **Fabric Warehouse**: it has no indexes.
- **Power BI**: VertiPaq keeps dictionaries and segments, not indexes.
- **Denodo**: it has no indexes.
- **Amazon Neptune**: it has no user-defined indexes.
- **Elasticsearch, OpenSearch**: an Elasticsearch index is the table; each
  field is indexed on its own (inverted index, doc values, points) and there
  are no secondary indexes to list or drop. Elasticsearch 7.15+ counts
  accesses per field (`_field_usage_stats`), a candidate for later;
  OpenSearch does not have it.
- **Pinecone**: its API has no counters for the use of an index or of a
  metadata field (the project's totals are in its Prometheus metrics).
- **Redis (Valkey, Dragonfly), etcd, ksqlDB**: they have no secondary indexes
  per table.
- **Manticore Search**: the table is the index.
- **Hive, Impala, Spark, Kyuubi, Cloudera, SQream, HeavyDB, NetSuite (ODBC)**:
  no indexes or foreign keys in their catalog.
- **DuckDB, files preset**: it queries files, which have no indexes.
- **Apache Calcite Avatica (generic preset)**: its protocol has no index
  metadata.
- **Trino, Presto, Starburst and Amazon Athena**: no indexes or keys in their
  catalog; each connector's are not exposed.
- **Apache Drill**: no indexes or keys in its catalog.
- **InfluxDB**: it indexes all tags by itself, with no per-table indexes or
  counters.
- **Solr**: like Elasticsearch, the collection is the index; there are no
  secondary indexes.
- **Apache IoTDB**: time series by path, no secondary indexes.
- **TDengine**: pending. TDengine 3 has indexes on the tags of a supertable
  (without usage counters), which are not listed yet.

### Tested against real servers

`index_usage_live` (SQL Server 2022, `dbine-test-sqlserver`): a table with a
primary key and two indexes; five seeks on one give 5 seeks, the other stays
at zero reads with writes (unused), and `since` comes with the start time.
`index_usage_babelfish_live` (`dbine-test-babelfish`): lists the indexes and
warns that there are no counters.

`crates/drivers/mysql/tests/index_usage.rs` (`dbine-test-mysql` 8.4,
`dbine-test-mariadb` 11.8, `dbine-test-tidb` 7.5, `dbine-test-tidb8` 8.5,
`dbine-test-oceanbase` 4.4.2, `dbine-test-greptimedb`): a table with a
primary key, a foreign key and two indexes; five lookups on one give 5 seeks,
the other stays without reads with writes (unused), a table scan adds scans
to the primary key (MySQL, MariaDB), the foreign key points to its table and
the unused index is dropped with the **Compare schemas** script
(`ALTER TABLE … DROP INDEX`). MySQL and MariaDB with counters: the warning
says they hold since startup, barring a later reset or activation. MySQL with
a user without SELECT on performance_schema: indexes and foreign keys
without counters, with the permission warning. MariaDB without `userstat` or
performance_schema: the warning on how to enable them; with `userstat`, the
counters. TiDB 7.5: no counters, with the version warning; 8.5: seeks with
health color, last read and counted writes; a user without SELECT on
`mysql.stats_meta` sees the reads without writes (nothing "unused") and the
warning that names the permission. OceanBase: indexes, foreign key, readable
counters (empty, see the table) and the drop. GreptimeDB: PRIMARY and TIME
INDEX without counters.

Oracle (`crates/drivers/oracle/tests/index_usage.rs`, Oracle 23ai Free,
`dbine-test-oracle`): `index_usage_live` creates a table with a primary key,
foreign key and two indexes (one with DESC and a function), does five lookups
on one and waits for the `DBA_INDEX_USAGE` flush: the used index gives 5
accesses with its last use, the other stays at zero with writes (unused), the
warning talks about the flush and the sampling, and **Drop index…** (the sync
script without that index, `DROP INDEX`) drops it.
`index_usage_without_privileges_live`: a user without SELECT_CATALOG_ROLE
sees the indexes, their size and the foreign keys without counters and with
the privilege warning; with MONITORING USAGE on all indexes they see which
one was used. A reader from another schema, with only SELECT on that table,
sees the indexes and foreign keys without size (unknown, not 0 KB).

`crates/drivers/postgres/tests/index_usage.rs` (`dbine-test-postgres`,
`-timescale`, `-yugabyte`, `-cockroach`): a table with a primary key, a
foreign key and three indexes (one partial); six lookups on one give 6 seeks,
the others stay without reads. In PostgreSQL and TimescaleDB the ordinary
index without reads comes out "unused" with the table's writes and the
partial one is left without writes (never "unused") with the partial index
warning; in YugabyteDB and CockroachDB, which do not count writes, they stay
at 0 %. In CockroachDB 26.x the indexes show as BTREE. The foreign key points
to its table and the partial index is dropped with the **Compare schemas**
script (`DROP INDEX`). In a TimescaleDB hypertable the index adds up its
chunks' scans. Against openGauss and Cloudberry, indexes and keys are listed
with counters; against Materialize, RisingWave, CrateDB and H2, without
counters. In `crates/drivers/dsql/tests/index_usage.rs` (DSQL against
`dbine-test-dsqlpg`) the indexes are listed without counters and one is
dropped with the sync script.

Spanner's `index_usage_live` (emulator, `dbine-test-spanner`): a table with a
primary key, a foreign key and two indexes (one NULL_FILTERED, the other with
`STORING`); it lists the primary key and the two indexes without the
foreign key's, with columns, `DESC` and stored ones, the foreign key, and the
warning that names the permission (the emulator has no `SPANNER_SYS`); it
drops an index with the sync script (`DROP INDEX`).

Dremio's `index_usage_live` (OSS, `dbine-test-dremio`): two reflections on a
`$scratch` table; the queries one accelerates give its reads (100 %), the
other stays at 0 % without writes; the sync drops it (`DROP REFLECTION`) and
creates it again.

BigQuery, Snowflake and Databricks only have unit tests (cloud services).
Still untested against a real service: the columns of `SHOW INDEXES` for
Snowflake hybrid tables and the `SYS_INDEX_*_PRIMARY` naming convention,
BigQuery's `JOBS` and `JOBS_BY_USER` error paths (and the filter by
`index_unused_reasons.base_table`, which if it fails falls back to the
simple count), the Unity Catalog `information_schema` joins in Databricks and
the read of `SPANNER_SYS.TABLE_OPERATIONS_STATS_HOUR` in a real Spanner (the
emulator does not have it).

Document and graph databases (`crates/drivers/<engine>/tests/index_usage.rs`):

- `mongodb` (`dbine-test-mongodb`): a collection with two indexes; five
  lookups on one give 5 reads, the other stays at 0 %, without writes
  (MongoDB does not count them per index) and with the warning that explains
  it, with size and `since`. In FerretDB (`dbine-test-ferretdb`) they are
  listed without counters.
- `neo4j` (`dbine-test-neo4j`): a constraint and two indexes; five lookups on
  one give 5 reads and its last read, the other stays at 0 %. Against Neo4j
  Enterprise (`dbine-test-neo4j-ee`), a user without SHOW INDEX sees the
  constraints' indexes with the privilege warning. In Memgraph
  (`dbine-test-memgraph`) they are listed without counters.
- `couchbase` (`dbine-test-couchbase`): `#primary` and two indexes; five
  queries on one give 5 reads, the other stays at 0 % with its size, without
  writes and with the initial build warning (it does not come out "unused").
- `cassandra` (`dbine-test-scylladb` and `dbine-test-cassandra`), `couchdb`,
  `orientdb` (with its LINK as foreign key) and `dynamodb` (DynamoDB Local):
  they list the key and the indexes without counters.

In all of them, **Drop index…** (the sync script without that index) drops
it. Cosmos DB only has unit tests.

Embedded and analytical (`crates/drivers/<engine>/tests/index_usage.rs`): a
table with a primary key, a foreign key and two indexes, five lookups on one.

- `sqlite` and `duckdb` (local files, without `#[ignore]`), `libsql`
  (`dbine-test-libsql`), `firebird` (`dbine-test-firebird`, Firebird 5) and
  `flightsql` (GizmoSQL, `dbine-test-flightsql`): they list the key, the two
  indexes and the foreign key, without counters and with the warning; SQLite
  and libSQL with the size from `dbstat`.
- `clickhouse` (`dbine-test-clickhouse`): the sparse key and two skip indexes
  with their size, without foreign keys, and the warning that names
  ClickHouse. `timeplus_index_usage_live` (`dbine-test-proton`): a stream with
  a minmax index lists it without counters, with the warning that names
  Timeplus Proton.
- `phoenix` (`dbine-test-phoenix`): the row key, two global indexes (one with
  its covered column) and a local one with DESC, which the sync drops and
  recreates identically.

In all but Flight SQL (which has no sync and drops it with `DROP INDEX`),
**Drop index…** drops it with the sync script. SAP HANA and the ODBC variants
with counters (Db2, Db2 for i, ASE) only have unit tests (there are no
containers); `crates/drivers/odbc/tests/index_usage.rs` tests the generic
preset through a real ODBC driver.

## Dependencies

Right click on a table, a view, a routine or a column › **View
dependencies…** opens a tab with what depends on that object: foreign keys,
indexes and primary keys, CHECK constraints, and views, routines and
triggers whose code uses it, with the lines where it appears. Each result
says how certain it is: **Confirmed** (the engine's catalog records it),
**Probable** (the code names the object; for a column, together with its
table) or **Review** (the name only appears inside a text, as in dynamic
SQL). Comments do not count, nor does a name qualified with another schema,
nor an alias. External applications and reports are not seen.

The contract is in `crates/dbine-driver/src/dependencies.rs`
(`Driver::supports_dependencies` and `Session::dependents`). The default
version works for all engines: it takes the foreign keys, indexes and checks
from `database_schema` and reads one by one the definitions of views,
routines, triggers, packages, synonyms, aliases, streams, tasks and sinks
(`CODE_KINDS`). Drivers that have a dependency registry use it instead:

- **SQL Server and Azure SQL Database**: a single query on
  `sys.sql_modules` brings only the bodies that name the object or that
  `sys.sql_expression_dependencies` records as users. Columns are only
  confirmed in objects with SCHEMABINDING (the catalog does not record
  columns in the others). Encrypted modules are listed as unreadable.
  **Babelfish** and **Fabric Warehouse** use the default version if their
  catalog does not have that view. A login that may not read
  `sys.sql_expression_dependencies` (by default only db_owner may) gets the
  default version too, and the tab says why.
- **Power BI**: relationships on a column are foreign keys, and measures,
  calculated columns and tables, calculation items and RLS filters come from
  `INFO.CALCDEPENDENCY()` (**Confirmed**) when the account has write
  permission on a model on capacity, else from a DAX-aware scan of the
  definitions (**Probable** / **Review**); the default scan can't read DAX.
  The `INFO.CALCDEPENDENCY()` query is filtered on what references the
  object, so only those rows travel. A model read with only
  `COLUMNSTATISTICS()` has nothing readable but its tables and columns, and
  the report says so. Native.
- **MySQL and MariaDB** (native): the keys that point at the table
  (`KEY_COLUMN_USAGE`, **Confirmed**); the views from `VIEW_TABLE_USAGE` /
  `VIEW_ROUTINE_USAGE` on MySQL 8.0.13+ (**Confirmed**, the same query
  brings the definition for the lines), else the `VIEWS` definitions that
  contain the name (`LIKE`, in the server) confirmed by the code
  (**Probable**); routines and triggers the same way (`ROUTINES`,
  `TRIGGERS`; the engines do not record them); a column's indexes
  (`STATISTICS`) and checks. Schema, index and constraint targets, other
  engines of the family (TiDB, OceanBase…) and a refused catalog use the
  default version, with a note.
- **ClickHouse**: one `system.tables` read filtered by the object:
  `dependencies_*` of the target (materialized views, **Confirmed**),
  `loading_dependencies_*` (dictionaries and defaults, **Confirmed**), and
  the rows whose `create_table_query` or `engine_full` contain the name,
  read as `references` reads them (views: **Probable**; Buffer, Dictionary,
  Distributed on a cluster that has the server). Merge tables show only when
  their pattern names the table literally. A column also looks at the
  sorting, partition, primary and sampling keys and the skipping indexes.
  Native.
- **Db2 LUW** (ODBC preset): `SYSCAT.VIEWDEP`, `ROUTINEDEP` (and the
  package's `PACKAGEDEP`), `TRIGDEP`, the triggers on the table, aliases
  and `SYSCAT.REFERENCES`, filtered by the object and with each source
  (**Confirmed**); dynamic SQL is found by one `LIKE` over routine and
  trigger text (**Probable** / **Review**); a column's indexes and checks
  from `INDEXCOLUSE` and `COLCHECKS`. Native. The other ODBC presets use the
  default version.
- **Firebird**: `RDB$DEPENDENCIES WHERE RDB$DEPENDED_ON_NAME = object`
  (**Confirmed**, per column too: views, routines, packages, triggers,
  CHECK constraints, expression indexes, computed columns), the foreign
  keys, and one query for the source that contains the name (lines, and
  `EXECUTE STATEMENT` text as **Probable** / **Review**). Native.
- **LanceDB**: native. A shallow clone (`CREATE TABLE … CLONE`) keeps its source's location in its manifest, so it depends on the source: the source's dependents are its clones, and a clone references its source. Every edge is LanceDB's own record.
- **Milvus**: native. A collection's dependents are its aliases, a field's
  dependent is its index and a function's input field has its output field as
  dependent (BM25's sparse vector, for example); an alias references its
  collection. There is no code that names objects and no foreign keys: every
  edge is the server's own record. Live on 2.6.27.
- **Qdrant**: native. A collection's dependents are its aliases and a payload
  field's dependent is its payload index, both **Confirmed**; an alias
  references its collection. Live on 1.20.2.
- **Chroma**: native. A field is used by its index: a metadata key by its
  inverted index, the document by its full-text index and the embedding by
  its vector index, read from the collection's schema and configuration. A
  collection has no code that names another and no foreign keys. On Chroma
  Cloud, an attached function reads a collection and writes another, and the
  written one keeps the function's id, but the API neither lists a
  collection's attached functions nor says which collection a function reads:
  the written collection names the function as what it reads from (an
  external source, by its id), and a collection's report says when the
  database has collections written by functions it can't tie. Live on 1.4.4
  for the indexes; the attached functions were never run on Chroma Cloud.
- **Pinecone**: native. There are no foreign keys or code that names objects:
  every edge is a record Pinecone keeps. A backup names the index it is of, a
  restore job the backup and the index it made, and a pod index made from a
  collection names it. An index restored from a backup uses that backup, and
  through it the index it was taken of. Conversions of vector indexes into
  document indexes are in the lineage too. Backups and collections aren't
  objects of the tree: they show as sources outside the index.
- **HelixDB**: native. An edge label depends on the node labels at its ends, and a property is used by its indexes. Live on v0.0.19.
- **Weaviate**: native, from the server's own schema. A collection's dependents
  are the collections with a cross-reference property that points at it
  (**Confirmed**, as a foreign key) and its aliases; a property's dependents
  are its inverted indexes (filterable, searchable, range); an alias
  references its collection. There is no code in the server that names
  objects. Live on 1.41.
- **The other engines**: the default version. In a database with thousands
  of routines it is slow, because it reads each definition separately. The
  PostgreSQL (`pg_depend`) and Oracle (`ALL_DEPENDENCIES`) versions are
  pending here.
  A model read with only `COLUMNSTATISTICS()` has nothing readable but its
  tables and columns, and the report says so.
- **PostgreSQL and the forks that keep its catalog** (TimescaleDB, AlloyDB,
  Cloud SQL, Aurora, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry,
  Greengage, KingbaseES, openGauss): native, two queries filtered by the
  object. `pg_depend` rows whose referenced object is the table, view,
  materialized view, sequence or routine (or its column) give the views, rules,
  routines, triggers, defaults, generated columns, checks, unique and
  exclusion constraints, indexes and policies that use it; `pg_constraint`
  gives the foreign keys and `pg_inherits` the inheriting tables (**Confirmed**).
  A routine that takes a table's row type is followed through the type. A
  routine whose body the catalog does not track (PL/pgSQL, any body before
  PostgreSQL 14) is searched by text: the server keeps only the bodies that
  hold the name and DBine parses those (**Probable** / **Review**). Other
  variants (Redshift, Yellowbrick, CockroachDB, Materialize, RisingWave,
  Denodo, CrateDB, H2) and the kinds the catalog does not answer for (a schema,
  an index, a constraint, a type) use the default version; so does a login
  that cannot read the catalog, and the tab says why.
- **Oracle and Oracle Autonomous Database**: native. `ALL_DEPENDENCIES` filtered
  by the referenced object gives the views, materialized views, routines,
  packages, triggers, types, synonyms (public ones too) and tables that use
  it, and `ALL_CONSTRAINTS` the foreign keys (**Confirmed**). It records no
  columns: for a column, only the dependents of its table are read and kept
  when their source names it (**Probable**), plus the column's own indexes and
  checks. What the dictionary cannot resolve (dynamic SQL, an invalid unit) is
  found by one `ALL_SOURCE` query that keeps, on the server, the PL/SQL whose text
  holds the name; only those are read (**Probable** / **Review**). Views have
  no source in `ALL_SOURCE`, so an invalid view is not searched. At most 300
  definitions are read; the rest are listed as unreadable.
- **SAP HANA**: native. `SYS.OBJECT_DEPENDENCIES` filtered by the base object
  gives the views, procedures, functions, triggers, synonyms and sequences
  that use it, and `SYS.REFERENTIAL_CONSTRAINTS` the foreign keys
  (**Confirmed**). A column is handled as in Oracle (the table's dependents
  whose source names it, plus its indexes and primary key), and dynamic SQL
  is searched in the definitions of the object's schema and the session's with
  one server-side `LIKE`. Verified with unit tests only: there is no HANA
  container to run it against.
- **LanceDB**: native. The lineage draws each table with its shallow clones.
- **Milvus**: native. The lineage draws each collection with its aliases and,
  inside it, each field with its index and each function with its input and
  output fields.
- **Qdrant**: native. The lineage draws each collection with its aliases and,
  when jobs are included, its optimizer.
- **Chroma**: native. The lineage draws each collection and, on Chroma Cloud,
  the collection an attached function writes with the function it comes from
  (an external source, by its id).
- **Pinecone**: native. The lineage draws each index with the backups and
  collections it came from or made, and with its conversions.
- **HelixDB**: native. The lineage draws each edge label with the node labels at its ends.
- **Weaviate**: native. The lineage draws each collection with its aliases
  and the cross-references that point from it to other collections.
- **The other engines**: the default version. In a database with thousands
  of routines it is slow, because it reads each definition separately. The
  version with MySQL's `VIEW_TABLE_USAGE` is pending.

Drivers that run in their own process (those downloaded on demand) answer
`Dependents` through the protocol; a process published earlier answers that
it does not know it and the app runs the default version through its other
calls.

### Engines without dependencies

The option does not appear (`supports_dependencies` is false) where there are
no foreign keys or objects with code that could depend on others:

- **Redis, Valkey, Dragonfly, etcd**: keys only.
- **Ahnlich**: stores of vectors and their indexes; no store depends on another.
- **Ahnlich AI**: the AI proxy's stores and their indexes; no store depends on another.
- **Amazon DynamoDB, Azure Cosmos DB, Apache Solr, Manticore Search**: tables,
  collections and indexes without views, routines or foreign keys (Cosmos DB's
  procedures are JavaScript that the driver does not list).
- **Chroma**: collections without views, aliases, routines or foreign keys.
- **Pinecone**: indexes of records, without views, routines or foreign keys.
- **Amazon Keyspaces**: no materialized views or functions (Cassandra and
  ScyllaDB do have them and go through the default version).
- **Amazon Neptune**: labels and relationships without saved queries.
- **InfluxDB 1 (InfluxQL), InfluxDB 2 (Flux), InfluxDB 3 (SQL), Apache IoTDB,
  TimechoDB**: measurements and series without objects that depend on others
  (InfluxDB's continuous queries and tasks are not listed).
- **LanceDB**: only a shallow clone depends on something: its source, whose files it reads, so dropping or pruning the source breaks it (see above). There are no views, routines or foreign keys.
- **Faiss**: each index is a file of its own; nothing names another, and there are no views, routines or foreign keys.

### Tested against real servers

`crates/drivers/sqlserver/tests/dependencies.rs` (SQL Server 2022,
`dbine-test-sqlserver`): a table with a primary key, an index and a CHECK on
a column, another table with a foreign key to it, a view with SCHEMABINDING,
one without it, a procedure that uses the column, one with dynamic SQL and
one that uses a column of the same name from another table. For the table:
the foreign key, the views and the procedure come out confirmed, the dynamic
SQL for review, and the other table's procedure does not appear. For the
column: the view with SCHEMABINDING is confirmed, the procedure as probable
(with the line `SELECT Pepe`), the index and the CHECK confirmed, and neither
the view that does not use it nor the other table's procedure appear. The
default version, run on the same database, finds the same code.

### What it uses, and the lineage

The same tab also lists **what the object itself uses** (an object, not a
column): the tables and views a view reads, the routines a procedure calls,
the tables a table's foreign keys point at, and sources outside the database
(a Power BI partition's, a linked server, a foreign table's remote one).
**Lineage** draws both directions as a diagram: what it uses to the left, what
uses it to the right, and each card's **+** loads one more level that way, up
to 200 cards. Right click › **View lineage…** opens it directly.

The contract is `Session::references` (`crates/dbine-driver/src/dependencies.rs`),
which returns a `DependencyReport` whose items are the objects used, plus
`external` for what is outside the database. The default version works for
every engine with definitions or foreign keys:

- **A table**: its foreign keys' tables, from `index_usage` when the driver
  reports it, else from `database_schema` (**Confirmed**). Its DDL isn't read:
  it's generated, not written (`ObjectKindInfo::generated_definition`).
- **Anything with written code** (views, routines, triggers, packages, Power
  BI's tables…): its own definition, read once. It takes the names written
  after `FROM`, `JOIN`, `INTO`, `UPDATE`, `EXEC`, `CALL`… (and the rest of a
  `FROM a, b` list), and those called as `name(`, leaving out keywords,
  built-in functions, strings and comments. Each name is then looked up in the
  database (`list_objects_page` by name, or the whole list once when there
  are more than 40 names or the driver can't look up by name). What doesn't
  resolve (an alias, a CTE, a column) drops out. A qualified name must match
  the object's schema; an unqualified one that several schemas have takes the
  object's own schema's. These are **Probable**, with the lines that name
  them.

Drivers whose engine records dependencies answer from their catalog instead:

- **SQL Server and Azure SQL Database:** one query reads what
  `sys.sql_expression_dependencies` records for the object. For a view,
  procedure, function or trigger, every name the server resolved to an object
  of the database comes out **Confirmed**: tables, views, routines, sequences,
  synonyms and user types, including `NEXT VALUE FOR` and parameter types. A
  trigger also lists its table. A table lists the tables its foreign keys
  point at, and the functions and types its computed columns and CHECK and
  DEFAULT constraints use (**Confirmed**, with the column or constraint as
  detail). A synonym lists its base object from `sys.synonyms`. Names written
  with another database or a linked server go to the external sources, with
  the server, database, schema and name the catalog records; a linked server's
  system comes from `sys.servers`. The definition is read once for the lines
  that name each object. Names the catalog leaves unresolved are looked up by
  name in a single query and come out **Probable**. Reading that view needs
  VIEW DEFINITION on the database and SELECT on the view (by default only
  db_owner has it). Without them, the default version runs and the tab says
  why.
- **Babelfish:** the same query runs, but Babelfish's
  `sys.sql_expression_dependencies` is always empty. Foreign keys and a
  trigger's table come from the catalog (**Confirmed**); what views and
  routines use comes from their definition, looked up by name (**Probable**).
- **Microsoft Fabric Data Warehouse:** the same query reads only
  `sys.sql_expression_dependencies` and the foreign keys (no linked servers,
  triggers or synonyms). If the warehouse refuses the view, the default
  version runs and the tab says so. Not yet tested against a real warehouse.
- **Oracle and Oracle Autonomous Database:** `ALL_DEPENDENCIES` gives what a
  view, materialized view, procedure, function, package, trigger, type or
  synonym uses (**Confirmed**), with the lines of its definition that name
  each object. A package is one object, so its spec and its body count
  together, and a type likewise with its body. A materialized view's container
  table is shown as the materialized view. What Oracle maintains (SYS's
  `STANDARD`, the `DBMS_*` packages and the public synonyms of them) is left
  out. A table's foreign keys come from `ALL_CONSTRAINTS` and the types its
  columns use from `ALL_DEPENDENCIES`; a synonym's object comes from
  `ALL_SYNONYMS`. Sources outside the database are listed with their server
  and service, taken from the link's host in `DBA_DB_LINKS` or `ALL_DB_LINKS`
  (else the link's name). These are a routine's remote objects through a
  database link, recorded in `ALL_DEPENDENCIES`, and a synonym's link. Oracle
  doesn't record views' and materialized views' links, so the `name@link`
  names in their code are read instead. An external table lists its files,
  with the access driver and the directory. An object that isn't VALID also
  gets what its code names, as the default version finds it (**Probable**). If
  `ALL_DEPENDENCIES` can't be read, the default version answers and the tab
  says so. Sequences use the default version.
- **PostgreSQL and the forks that keep its catalog** (TimescaleDB, AlloyDB,
  Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, YugabyteDB, Greenplum,
  Cloudberry, Greengage, KingbaseES, openGauss): everything comes from
  `pg_depend` and is **Confirmed**. A view or materialized view lists the
  tables, views, sequences and functions its rewrite rule uses. A trigger
  lists its table, its function and what its `WHEN` calls. A function or
  procedure with a SQL-standard body (PostgreSQL 14+) lists what that body
  uses, plus any table whose row type is in its signature; other bodies
  (PL/pgSQL, a string) aren't tracked by the engine, so the default scan of
  their text is added (**Probable**). A table lists its foreign keys' tables,
  the sequences and functions of its defaults and generated columns, the
  functions of its checks and index expressions, what its row-level security
  policies read, the parent of a partition or inherited table, and the
  sequences it owns. A foreign table's remote source goes in the external
  sources: the wrapper (`postgres_fdw`, `mysql_fdw`…), the server's host and
  port, and the remote database, schema and table from its options (user
  mappings are never read). The server's objects and extension functions are
  left out. If the catalog can't be read, the default version runs and the tab
  says why.
- **Amazon Redshift:** views from `pg_depend` and `pg_rewrite`
  (**Confirmed**), plus the default text scan, since late-binding views record
  nothing. Everything else uses the default version.
- **Yellowbrick:** PostgreSQL's catalog without policies, inheritance or
  foreign tables (**Confirmed**), plus the default text scan.
- **CockroachDB:** tables, views and materialized views from
  `crdb_internal.backward_dependencies` (the tables, views and sequences they
  use) and the foreign keys, **Confirmed**. An object in another database (a
  cross-database view) is an external source. CockroachDB doesn't expose what
  functions use, nor which functions a view calls: those come from the text
  (**Probable**), and routines use the default version.
- **Materialize:** `mz_internal.mz_object_dependencies`, **Confirmed** (user
  objects only). Objects in another database, and the connections that sources
  and sinks use, are external sources.
- **RisingWave:** `rw_catalog.rw_depend`, **Confirmed**. A materialized view
  also lists the base tables of the views it reads, as the engine records
  them. A source's or connector table's connector (Kafka, CDC…) is an external
  source, with only its plaintext properties.
- **Amazon Aurora DSQL:** PostgreSQL's `pg_depend` for views, functions and
  table defaults, checks and indexes (**Confirmed**), always merged with the
  default text scan, since DSQL's catalog is a subset. It has no foreign keys,
  triggers or foreign tables.
- **Denodo, CrateDB, H2:** the default version.
- **MySQL (and Aurora MySQL, Cloud SQL for MySQL):** From MySQL 8.0.13, a
  view's tables and views come from `information_schema.VIEW_TABLE_USAGE` and
  its functions from `VIEW_ROUTINE_USAGE` (**Confirmed**), with the lines of
  the view that name them. A trigger's table comes from
  `information_schema.TRIGGERS` (**Confirmed**, with `BEFORE`/`AFTER` and the
  event). A table's foreign keys come from `KEY_COLUMN_USAGE` (**Confirmed**).
  Procedures and functions, and views on older versions, use the default scan
  of their code (**Probable**). In MySQL a schema is a database and a
  connection opens one, so anything in another database goes under external
  sources with that database: a view's tables, a name qualified with another
  database in the code, or a foreign key to another database. A FEDERATED
  table's remote host, database and table come from its `CONNECTION` (or from
  `mysql.servers` for a `CREATE SERVER` link), without the user or password.
  `information_schema` only shows rows the login has privileges on, so what it
  hides is Probable at most. When the login can't see an object's code, the
  report says so.
- **MariaDB:** It has no view usage tables, so views, procedures and functions
  use the default scan of their code (**Probable**), including the first table
  of the nested joins MariaDB stores views with. A trigger's table comes from
  `information_schema.TRIGGERS` and a table's foreign keys from
  `KEY_COLUMN_USAGE` (**Confirmed**). Objects of another database are external
  sources with that database. FederatedX tables give their remote host,
  database and table. CONNECT tables give their source by `TABLE_TYPE`: a
  server and table for MYSQL, ODBC, JDBC and MONGO, a file for the file types,
  or a table of the same server for PROXY and similar types. User names and
  passwords are never copied.
- **TiDB:** Views use the default scan of their code (**Probable**). A table's
  foreign keys come from `KEY_COLUMN_USAGE` (**Confirmed**). A key to another
  database becomes an external source with that database. TiDB 7.5's catalog
  reports the table's own database for such a key, so the database is taken
  from `SHOW CREATE TABLE`. TiDB has no routines or triggers.
- **OceanBase (MySQL mode):** Views, procedures and functions use the default
  scan of their code (**Probable**); 4.4 has no view usage tables. A trigger's
  table comes from `information_schema.TRIGGERS` and a table's foreign keys
  from `KEY_COLUMN_USAGE` (**Confirmed**). Objects of another database,
  including a foreign key's parent, are external sources with that database.
- **StarRocks, Apache Doris and VeloDB:** Views and materialized views use the
  default scan of their code (**Probable**). A name in another catalog
  (`hive_cat.db.t`) is an external source, with the catalog's type from `SHOW
  CATALOGS` and its name; the default catalog counts as this one. An external
  table (`ENGINE=MYSQL`, `HIVE`, `ELASTICSEARCH`, `JDBC`…) gives its host or
  metastore, database and table from its `PROPERTIES`, without user or
  password.
- **SingleStore, Databend, GreptimeDB and Manticore:** The default version
  (code scan, **Probable**). Names qualified with another database go under
  external sources; Manticore has neither views nor foreign keys.
- **Db2 (LUW):** What an object uses is read from Db2's dependency catalog. A
  view's tables and views come from `SYSCAT.VIEWDEP`. A procedure's or
  function's come from `SYSCAT.ROUTINEDEP` (all overloads of the name), and
  for SQL routines also from their package in `SYSCAT.PACKAGEDEP`; routines
  are named by their real name and kind from `SYSCAT.ROUTINES`. A trigger's
  come from `SYSCAT.TRIGDEP` plus the table it is defined on, an alias's from
  its base object in `SYSCAT.TABLES`, and a table's foreign-key parents from
  `SYSCAT.REFERENCES`. All of these are **Confirmed**. The object's own source
  is also read, to show the lines that name each object and to add, as
  **Probable**, any name the catalog didn't record. A nickname is shown as an
  external source with its federated server, database, remote schema and
  table. Sequences and types use the default version. Without access to the
  `SYSCAT` views (a database created `RESTRICTIVE`), everything falls back to
  the default version and the tab says so. Db2 for i and Db2 for z/OS use the
  default version.
- **SAP HANA:** What an object uses is read from `SYS.OBJECT_DEPENDENCIES`:
  the direct dependencies of a view, procedure, function, trigger, synonym or
  sequence, with the base object's type as its kind (a table type is shown as
  a type). A table's foreign-key parents come from
  `SYS.REFERENTIAL_CONSTRAINTS`. All of these are **Confirmed**. Objects in
  `SYS` and `PUBLIC` are left out. The object's own source is also read, to
  show the lines that name each object and to add, as **Probable**, any name
  the catalog didn't record. A virtual table's remote source, database, owner
  and object from `SYS.VIRTUAL_TABLES` are shown as an external source, both
  when the virtual table is the object and when the object uses it; the remote
  source's adapter is shown when the login can read `SYS.REMOTE_SOURCES`.
  Table types use the default version. Not yet tested against a real HANA
  server.
- **Firebird:** What an object uses is read from `RDB$DEPENDENCIES` for views,
  procedures, functions, triggers and packages. Each object appears once, the
  column-level rows are combined, and a packaged routine is shown as its
  package, with the routines it calls. Tables are told apart from views
  through `RDB$RELATIONS`, and generators, domains, procedures and functions
  are shown with their own kinds. A table's foreign-key parents come from
  `RDB$RELATION_CONSTRAINTS` and `RDB$REF_CONSTRAINTS`. All of these are
  **Confirmed**. System objects, exceptions, collations and the domains
  Firebird creates for columns are left out. The object's own source is also
  read, to show the lines that name each object and to add, as **Probable**,
  any name the catalog didn't record. Firebird records no external sources, so
  `EXECUTE STATEMENT … ON EXTERNAL` doesn't appear. Sequences and domains use
  the default version. Firebird 3 or later.
- **Power BI:** What a measure, a calculated column or table, a calculation
  group's items, a role's RLS filters or a model function uses comes from
  `INFO.CALCDEPENDENCY()`, filtered on the object, when the account has write
  permission on a model on capacity (**Confirmed**); otherwise DBine reads the
  DAX expressions and resolves the tables, columns, measures and functions
  they name against the model (**Probable**). A table also lists the tables
  its relationships point at (**Confirmed**). Its sources outside the model
  come from each partition's Power Query (M): SQL Server, Databricks,
  Snowflake, PostgreSQL, Oracle, MySQL, ODBC, Excel, CSV, SharePoint, Web and
  other `X.Database` sources. They are reported with the server, database,
  schema and table that the navigation steps or the native query reach, with
  parameter values filled in (passwords and keys are left out). Shared
  expressions, parameters and other tables named in the M are listed as
  **Probable**. Without write permission the expressions are hidden and the
  tab says so. Direct Lake partitions are not read yet.
- **MongoDB and DocumentDB:** What a view uses comes from its stored
  definition in `listCollections`: `viewOn` and the pipeline's `$lookup`,
  `$graphLookup`, `$unionWith`, `$merge` and `$out`, including sub-pipelines,
  all **Confirmed**. A collection in another database is listed as an external
  source. Collections use nothing: documents reference each other only by
  convention. FerretDB has no views.
- **Cassandra, ScyllaDB and Amazon Keyspaces:** What an object uses comes from
  `system_schema` and is **Confirmed**: a materialized view's base table
  (`system_schema.views`), the user-defined types used by a table's columns, a
  type's fields and a function's arguments and result, and an aggregate's
  state and final functions (`system_schema.aggregates`). CQL has no foreign
  keys. Keyspaces has only tables and types.
- **ClickHouse and Timeplus:** What an object uses is read from
  `system.tables`. A view's or materialized view's stored definition, which
  ClickHouse keeps with its names qualified, is searched for the tables, views
  and dictionaries it names (including those in `dictGet` and `joinGet`); they
  are resolved in one query across the server's databases and are
  **Probable**, with their lines. A materialized view's source tables are
  **Confirmed**, because `system.tables` lists the view in their
  `dependencies_table` (Timeplus does the same for plain views), and so are
  its `TO` table (`INTO` on Timeplus) and a refreshable view's `DEPENDS ON`
  views. On recent servers, `loading_dependencies_*` confirms a dictionary's
  source table and the dictionaries a table's defaults read. A table's engine
  arguments give Distributed's underlying table (an item when the cluster
  includes this server, otherwise a source outside), the tables a Merge table
  matches, Buffer's destination and Dictionary's dictionary, all
  **Confirmed**. MySQL, PostgreSQL, MongoDB, S3, URL, File, Kafka and similar
  engines, a dictionary's non-local `SOURCE`, and table functions such as
  `remote()`, `mysql()` or `s3()` in a view are listed as sources outside the
  database, keeping only their host, database, table, path or URL. An object
  in another database of the server is listed with that database as its
  schema.
- **BigQuery:** Metadata queries are billed jobs, so what an object uses is
  read only from the REST API: a view's or materialized view's query from
  `tables.get`, a SQL function's or procedure's body from `routines.get`. The
  names they use (`project.dataset.table`, `dataset.table`, or a bare name in
  the object's own dataset) are looked up with `tables.get` or `routines.get`,
  or one `tables.list` per dataset when there are many, and are **Probable**,
  with their lines; CTEs and aliases drop out. A table's declared foreign keys
  and the base table of a snapshot or clone are **Confirmed**. Tables of
  another project, an external table's files, `EXTERNAL_QUERY` connections
  (with the tables their query names), JavaScript libraries and remote
  function endpoints are listed as sources outside the database. What
  **Data Lineage** saw feed a table, view or materialized view (a
  `searchLinks` call on the `target` side, **Confirmed**, with the day it last
  ran and the process that carried it) is added; the API is not a query job,
  so this stays free, and it adds nothing when the API is off or not allowed.

  **What reads a table (the Dependencias panel), native first:** one
  `searchLinks` call on the `source` side of the Data Lineage API
  (`datalineage.googleapis.com`, `bigquery:project.dataset.table`, in the
  dataset's location) is the source: the tables and views that were written
  from it, **Confirmed**, each with the day it last ran and its process
  (`batchSearchLinkProcesses` and `processes.get`: the process's name and
  system, such as BigQuery, Composer or Dataflow); a target in another project
  or a non-BigQuery asset is listed outside the database. It needs the API
  enabled in the project and `roles/datalineage.viewer`, and it only knows jobs
  that ran after the API was enabled, for 30 days. When the API is off,
  forbidden or has nothing, the query jobs of the last 14 days are read from
  `INFORMATION_SCHEMA.JOBS_BY_PROJECT` of the dataset's region
  (`referenced_tables` and `destination_table` of jobs that finished OK:
  **Confirmed**; needs `bigquery.jobs.listAll`): it is billed by the bytes it
  scans, so it never selects the query text, it filters on `creation_time` (the
  partition) and it is dry-run first and skipped, with a note, past 1 GiB. The
  views, materialized views and routines that name the table come from one
  query on the dataset (`INFORMATION_SCHEMA.TABLES.ddl` and `ROUTINES.ddl`, the
  name filtered by the server, **Probable**, with the lines), and the tables
  whose foreign keys point at it from one query on `TABLE_CONSTRAINTS` and
  `CONSTRAINT_COLUMN_USAGE` (**Confirmed**); both are metadata views, billed
  the 10 MB minimum. Only when those can't be read does the generic scan run
  (one billed job per object), with a note. A reader in another dataset shows
  only if Data Lineage or the jobs saw it: definitions are searched in the
  table's own dataset.

  **Native vs generic (BigQuery lineage):** one table's lineage is native
  (Data Lineage, then the jobs history, then the dataset's definitions in one
  query). The lineage of a dataset is native too: its definitions in one query
  (views and routines, **Probable**), the foreign keys in one query, and for the
  tables one `searchLinks` call each (up to 150 tables, eight at a time; the
  first alone, so an API that is off isn't asked 150 times). When the API
  can't answer, or has no links at all, the jobs history gives every pair of the
  dataset in one query (same filters and dry run). The generic scan runs only if
  the definitions query can't be read. Column lineage isn't read. Not tested
  against a real project (no account was available): the requests and the
  answers are checked against Google's documentation and a fake service in
  unit tests; what is unverified is listed in the tests' report (the lineage
  location of a multi-region dataset, the exact shape of a BigQuery process, and
  that `CONSTRAINT_COLUMN_USAGE` names the referenced table of a foreign key,
  which the existing schema read already assumes).
- **Snowflake:** What an object uses comes from
  `SNOWFLAKE.ACCOUNT_USAGE.OBJECT_DEPENDENCIES` (**Confirmed**), merged with
  its own definition read as in the default version (**Probable**).
  Procedures, which the view doesn't track, and objects newer than its lag of
  up to three hours come from the definition alone, and when the catalog has
  nothing yet a note says so. Objects of another database, stages,
  integrations and an external table's location
  (`INFORMATION_SCHEMA.EXTERNAL_TABLES`) are listed as sources outside the
  database. A table's foreign keys are **Confirmed**. Without access to
  ACCOUNT_USAGE (IMPORTED PRIVILEGES on the SNOWFLAKE database), the
  definition is used and a note says so. For a table or view, what it was
  made from also comes from `SNOWFLAKE.CORE.GET_LINEAGE` (upstream, one
  level; **Confirmed**), which covers data movement too (`CREATE TABLE AS
  SELECT`, `INSERT … SELECT`, `MERGE`, `COPY INTO`, clones). What reads a
  table or view is the same call downstream, completed for that one object
  with `OBJECT_DEPENDENCIES` (`WHERE referenced_* = ?`, never the whole
  account) and the tables whose foreign keys point at it
  (`INFORMATION_SCHEMA`); no definition is read. The call needs Enterprise
  Edition or higher and the `VIEW LINEAGE` privilege (PUBLIC has it by
  default); without it only the structural catalog and foreign keys answer,
  with a note. Any other object (a function, a view's column…) asks the
  structural catalog alone. Only when neither can be read does the
  contract's scan of definitions run, with a note. It has no lineage for shared
  databases, the `SNOWFLAKE` database or `INFORMATION_SCHEMA`, keeps one
  year, and doesn't know data movement before November 2024. A procedure
  that only names the table isn't in it (a note-less gap when the call
  answers). Not yet tested against a real account.

  **Native vs generic (Snowflake lineage):** the lineage of one table or
  view is native (`GET_LINEAGE` one level, expanded by asking again about
  the neighbor; the structural catalog and foreign keys for that object
  only); the generic scan of definitions is only the fallback. The lineage
  of a whole database stays the catalog read (`OBJECT_DEPENDENCIES`,
  narrowed to the schemas asked for) plus the generic scan for what the
  catalog doesn't track; `GET_LINEAGE` isn't added there because it answers
  for one object at a time (one call per object would be the whole database
  again).
- **Databricks:** For tables, views and materialized views, what they use
  comes from Unity Catalog's lineage API
  (`/api/2.0/lineage-tracking/table-lineage`): upstream tables of the same
  catalog are **Confirmed**, with the notebooks or jobs that carried them.
  Tables of other catalogs, upstream files, and the notebooks, jobs,
  pipelines, queries and dashboards that wrote the table are listed as sources
  outside the database, each with a link to it in the workspace. Views,
  materialized views and functions also have their definition read as in the
  default version (**Probable** until lineage confirms it), where a name of
  another catalog is a source outside. Unity Catalog's informational foreign
  keys are **Confirmed**. Lineage covers what has run since September 2024.
  For `hive_metastore`, or without BROWSE or SELECT on the table, the
  definition and the keys are used and a note says so. Not yet tested against
  a real workspace.
- **Dremio:** For a table or view, what reads it and (for a view) what it
  reads come from the catalog's own lineage graph,
  `GET /api/v3/catalog/{id}/graph` (its `parents` and `children`), after one
  `GET /api/v3/catalog/by-path/…` for the id; both over the REST login the
  driver already uses. Datasets of the target's own space or source are
  **Confirmed** items; those of another space or source are listed as sources
  outside the database. One object costs two calls and each expansion of a
  card asks the same for that neighbor, so no definition is read.
  Dremio documents the graph call for Enterprise and Cloud: where it isn't
  there (the open-source edition answers 404), the login can't see the
  dataset, or the target is a column or anything but a table or view, the
  default scan of definitions runs, with a note. A table's own parents
  (a table reads nothing) and the lineage of the whole database stay the
  default version: Dremio has no call for the whole graph, it would be one
  call per dataset. Column lineage and reflections' dependencies aren't read.

  **Native vs generic (Dremio lineage):** per object, native (the graph
  API); whole database, generic. Tested with a fake REST server (the two
  calls, the parsing and the fallback), not against a real Dremio: there is
  no Dremio test container, and the graph call is not in the open-source
  edition.

  **Per table or view (the Dependencias panel), native first:** one statement
  over `system.access.table_lineage` for that table only, in both directions
  (`target_table_full_name = t` is what feeds it, `source_table_full_name = t`
  is what reads it), with an `event_date` window of the last 90 days so the
  partitions are pruned, `GROUP BY ALL` and a limit of 5,000 rows. The same
  rows carry the notebook, job, pipeline, query or dashboard of each line.
  Expanding a card in the diagram asks the same statement for that neighbor.
  Only when that system table can't be read (no SELECT on it, no `system`
  schema) is the lineage API (`/api/2.0/lineage-tracking/table-lineage`, every
  page of it) asked instead, and only when neither answers (or for
  `hive_metastore`, a function or a column) does the generic scan of
  definitions run, with the note. What reads a table is completed with the
  views whose definition names it (one query over `information_schema.views`,
  **Probable**) and the tables whose foreign keys point at it. Nothing reads
  the catalog's definitions one by one.

  **Native vs generic (Databricks lineage):** the lineage of one object is
  native (system table, then REST). The lineage of a whole database is native
  too (one query over `system.access.table_lineage`, the last 90 days,
  narrowed to the schemas asked for) plus the generic scan of definitions for
  what hasn't run. The names of jobs, pipelines, queries and Lakeview or
  legacy dashboards are looked up in parallel (eight at a time) and kept for an
  hour; Databricks has no call that gives a notebook's name from its id, so a
  notebook shows its id with a link to it. Column lineage
  (`system.access.column_lineage`) isn't read.

The engines not listed here use the default version. A driver process
published before answers `References` with Unsupported, and the app runs the
default version through its other calls.

#### Server jobs in the lineage

On an engine with [server jobs](#server-jobs), what uses an object also lists
**the jobs whose steps run it**: a SQL Server Agent step that `EXEC`s the
procedure, a pg_cron command, a `DBMS_SCHEDULER` job, a MySQL event… So the
lineage goes all the way from a table to the view that reads it, the
procedure that reads the view and the job that runs the procedure. In the
diagram each job is a card of its own to the right (one per job, by its id),
with nothing further right; its **+** on the left shows what its steps use,
and opening it shows the job in its connection's **Management** node. A job's tab
there has **View lineage…**, with the job in the middle.

The contract is `Session::job_dependents` and `Session::job_references`
(`crates/dbine-driver/src/dependencies/job_scan.rs`). `get_dependents` adds
the first to the object's dependents (`DependencyReport::jobs`) when the
driver has `Capabilities::jobs`, and `get_job_references` answers the second.
The default version works for every engine whose driver lists its jobs:

- It reads the job list (`Session::jobs`) and each job's steps
  (`Session::job_detail`), at most 300 jobs; past that, a note says how many
  were read. The list's own notes (only the jobs this user may see, a
  scheduler that isn't installed) show with the result.
- Each step's command is searched for the object as a view or routine's code
  is: **Probable** when it names it as code, **Review** when only inside a
  string (dynamic SQL); comments and variables never count.
- A step that runs in another database (its `target`, or the job's group,
  when either is one of the server's databases) counts only when it names
  the object with its database (`ventas.dbo.sp_cargar`, `ventas..sp_cargar`,
  `ventas.sp_cargar` without schemas). An unqualified name there is that
  database's object.
- A step the engine records as running a stored procedure by name (a
  `DBMS_SCHEDULER` job or program of type `STORED_PROCEDURE`, a Db2
  `ADMIN_TASK`, a HANA, Vertica or Altibase scheduled procedure) is
  **Confirmed**.
- What a job's steps use resolves against the database the lineage is open
  on, as a routine's source does; names in a step that runs in another
  database, or qualified with another of the server's databases, are listed
  as sources outside with that database.
- A job that is already one of the object's dependents as an object (a
  ClickHouse refreshable materialized view) isn't listed twice.

**Engines:** every engine in the [server jobs](#server-jobs) tables gets
them, except:

| Engine | What is different | Reason |
|---|---|---|
| Snowflake | Tasks show as objects, not as jobs | A Snowflake job is a task, which the lineage already lists as an object of its own (kind `task`, read with views and routines). A task's tab under **Management** still opens its lineage. |
| Databricks | Jobs that write a table also show on its left | Unity Catalog's lineage lists the notebooks and jobs that wrote a table as sources outside (see above); the job scan adds, to the right, the jobs whose SQL tasks name it. A job that both reads and writes a table shows on both sides. |
| Power BI | No jobs in the lineage | Its jobs are a model's refreshes, which run no code that names an object. |
| Engines without server jobs ([list](#engines-without-server-jobs)) | No jobs in the lineage | There are no jobs to read. |

Tested against real servers (ignored tests, run by hand):
`crates/drivers/sqlserver/tests/lineage_jobs.rs` (SQL Server Agent: a step in
the object's database, a step in `master` by the three-part name, another
database's step not counted), `crates/drivers/postgres/tests/lineage_jobs.rs`
(pg_cron, with `schedule_in_database` in another database not counted) and
`crates/drivers/oracle/tests/lineage_jobs.rs` (`DBMS_SCHEDULER`: a
`STORED_PROCEDURE` job **Confirmed**, a PL/SQL block **Probable**).

### Lineage of a whole database

Right click on a database, a schema, a folder (Tables, Views…) or a Power BI
model › **View lineage…** opens the lineage of all of it, not of one object:
every object is a card and every dependency a line (solid = the engine's
catalog, dashed = read from code), with the sources outside the database and
the server's jobs. Above about 200 objects it opens as an overview with one
card per schema (the line's width is how many dependencies cross) and a double
click opens a schema; it can be filtered by kind and text, to the confirmed
lines only, and to the objects that have dependencies. Nothing about columns:
it is object level.

The contract is `Session::lineage_graph` (`crates/dbine-driver/src/dependencies/graph.rs`),
which returns a `LineageGraph`: the objects, the edges (from the used object to
the one that uses it), the external sources and the jobs, with `truncated`,
`notes` and `unreadable`. The default version works for every engine that has
**View dependencies…**: it lists the objects once, takes the foreign keys from
`database_schema` (**Confirmed**), reads the definition of each object whose code
someone wrote (up to 600) and resolves the names it uses against that list
(**Probable**, with the lines), and adds the jobs and what their steps use.
Engines that record dependencies override it with one catalog read instead of
one per object, and load it when the tab opens. The others show what the scan
does and an **Analizar** button, because reading every definition can take long.

| Engine | Source of the whole-database graph |
|---|---|
| SQL Server, Azure SQL, Fabric | `sys.sql_expression_dependencies` + `sys.foreign_keys` (**Confirmed**), the definitions only for the lines and for the names the catalog leaves unresolved (**Probable**); other databases and linked servers as external sources; SQL Server Agent jobs |
| PostgreSQL and the forks that keep its catalog (TimescaleDB, AlloyDB, Cloud SQL, Aurora, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry, Greengage, KingbaseES, openGauss) | `pg_depend` + `pg_rewrite` + `pg_constraint` (**Confirmed**: views, routines, triggers, defaults, checks, indexes, policies, inheritance); routines whose body the catalog doesn't track are parsed (**Probable**); foreign tables as external sources; pg_cron jobs |
| CockroachDB, Materialize, RisingWave, Redshift, Yellowbrick | their own catalogs (`crdb_internal.backward_dependencies`, `mz_object_dependencies`, `rw_depend`); Redshift lists views and routines only and parses every source; Yellowbrick has no policies, inheritance or foreign tables |
| Oracle | `ALL_DEPENDENCIES` + `ALL_CONSTRAINTS` + `ALL_SYNONYMS` (**Confirmed**); database links and other schemas as external sources; `DBMS_SCHEDULER` jobs |
| Db2 LUW | `SYSCAT.VIEWDEP`, `ROUTINEDEP`, `PACKAGEDEP`, `TRIGDEP` and `REFERENCES`; nicknames as external sources |
| SAP HANA | `SYS.OBJECT_DEPENDENCIES`, `SYS.REFERENTIAL_CONSTRAINTS`, virtual tables as external sources |
| MySQL, MariaDB | `VIEW_TABLE_USAGE` and `VIEW_ROUTINE_USAGE` (MySQL 8: **Confirmed**; MariaDB and older MySQL read each view's definition: **Probable**), `KEY_COLUMN_USAGE`, `TRIGGERS`; routines parsed; events as jobs |
| ClickHouse | `system.tables` (`dependencies_*`, materialized views' targets, Distributed, Buffer and Dictionary sources), views' queries (**Probable**); dictionaries are nodes |
| Snowflake | `ACCOUNT_USAGE.OBJECT_DEPENDENCIES` (**Confirmed**, with its latency, narrowed to the schemas asked for), external tables' files; tasks stay nodes; one table or view: `SNOWFLAKE.CORE.GET_LINEAGE` (Enterprise Edition) |
| Databricks | `system.access.table_lineage` (**Confirmed**, last 365 days, up to 200,000 rows): jobs, notebooks, pipelines, queries and dashboards as external sources; definitions and foreign keys from the default scan |
| BigQuery | the dataset's views, materialized views and routines in one `INFORMATION_SCHEMA` query (**Probable**), foreign keys in one query, and Data Lineage's `searchLinks` per table (**Confirmed**, last 30 days of what ran since the API was enabled), or the last 14 days of `JOBS_BY_PROJECT` in one dry-run-guarded query when the API is off; other datasets, projects and Cloud Storage as external sources; scheduled queries as jobs |
| MongoDB | the views' `viewOn` and pipelines (`$lookup`, `$graphLookup`, `$unionWith`) (**Confirmed**) |
| Power BI | `INFO.CALCDEPENDENCY()` for the whole model in the lineage (and filtered by the object in dependents) (**Confirmed** with write permission on a model on capacity; else the DAX is resolved against the model: **Probable**), relationships, roles' table filters, and each partition's Power Query sources as external sources |

Every other engine with **View dependencies…** uses the default version. What
is left out, and why:

| Engine | What is missing | Reason |
|---|---|---|
| Db2 LUW | functions and triggers aren't nodes | the ODBC driver's object list doesn't include them yet, so the edges through them aren't drawn |
| PostgreSQL family | foreign tables aren't nodes; triggers with the same name on different tables merge; overloaded routines are one node per name | the explorer doesn't list foreign tables, and `ObjectRef` carries no table or signature |
| Oracle | views over `name@link` show no external source | Oracle doesn't record views' links |
| SQL Server | references to system objects of another database aren't external sources | the catalog doesn't record them |
| ClickHouse | Merge tables' regular expressions aren't resolved | they aren't a name |
| Aurora DSQL, Denodo, CrateDB, H2 | the default version | no catalog read worth a query |
| Power BI | columns, hierarchies and perspectives aren't nodes; no jobs; the schema filter doesn't apply | object level only; its refreshes run no code that names an object; a model has no schemas |

Tested against real servers: SQL Server (with the Agent), PostgreSQL,
CockroachDB, pg_cron, Oracle, Db2, MySQL, MariaDB, ClickHouse and MongoDB, and
the PostgreSQL test also against YugabyteDB and TimescaleDB. Not against a
real server: SAP HANA, Snowflake, Databricks, BigQuery, Power BI, Materialize, RisingWave,
Redshift, Yellowbrick, Greenplum, EDB and the other PostgreSQL forks, Azure SQL,
Fabric and Babelfish (unit tests of the queries and the row mapping only).

### Lineage in chunks (Power BI)

A semantic model with thousands of objects can't be read in one call: the dependencies of every measure and
column in one `INFO.CALCDEPENDENCY()` is what ran past the limit and showed nothing. The lineage of a Power BI
model is therefore read as a loop of short calls (`get_lineage_chunk`), each with its own limit (the
`lineage_open_timeout_secs` setting, 900 s by default and 3600 s at most), and the diagram fills in:

| Chunk | What it reads | Cost |
|---|---|---|
| `structure` | the nodes, relationships, roles, Power Query sources and names; DAX as tokens when the engine's dependencies aren't asked | the model's metadata (cached 60 s, kept alive while the loop runs); no DAX call |
| `dependencies` (50 expressions each) | `INFO.CALCDEPENDENCY()` filtered on those expressions' names (`Confirmed`); the tokens (`Probable`) if the engine refuses that batch | one DAX query per batch |
| `consumers` | the reports and dashboards that read the model | one request per report list and per dashboard (cached 60 s) |

After each chunk the host merges it into the graph so far (`LineageGraph::absorb`) and saves it in the explorer
cache (`lineage`, same key as the whole graph). `LineageGraph.next` says which chunk follows, so a graph left
half way resumes there at the next opening; `failed` lists the chunks that failed twice (the loop goes on, the
banner says how many objects are missing and offers to read just that chunk again). A graph with `next` or
`failed` is never shown as complete ("Linaje parcial: ..."). Merged, the chunks are the graph the single call
(`get_lineage_graph`, still used by the search and the precompute) answers: a test checks it with the fake service.
A complete saved graph younger than 6 h is shown as it is; "Actualizar" reads everything again.

Contract: `LineageScope.step`, `LineageGraph.next` and `LineageGraph.failed` are new fields with
`#[serde(default)]`; no new `Call` (Bastion's `classify` is unchanged). A driver that doesn't read in chunks
ignores `step` and answers the whole graph with nothing `next`. Only Power BI reads in chunks so far.

Not covered: against a real tenant the per-batch cost, whether the filtered `INFO.CALCDEPENDENCY()` is cheaper
than the whole-model query on a model with thousands of expressions, and the 50-expression batch size are
inferences; nothing here was run on the DBA's 1,700-model tenant.

### Lineage cache

Reading a database's lineage can take long (every definition, every catalog), so it follows the explorer's
cache architecture: the graph of each database and scope is saved in `cache.db` (kind `lineage`; names,
structure and the lines of code that name an object, no rows or secrets), and for Power BI each model's
external sources (kind `lineage_sources`). Opening the lineage draws the saved graph at once with its age and
reads the server again, which always replaces it. After a successful connect, a low-priority task precalculates
the lineage of each database (the default one first, one at a time, skipping what is younger than 6 hours, 5
minutes per database and 15 in all, stopped when the connection drops) and, on a Power BI connection, the sources
of each model (four at a time). The explorer's refresh of a database drops its saved lineage; editing or deleting
a connection drops all of it. Settings › General switches the precalculation off and clears the saved lineage.
Connections of DBine Enterprise (`ent-`) are saved and precalculated only when the company allows the explorer
cache (`explorer_cache` in the server's settings). The diagram of a single object and a refresh after DDL run
from DBine are not served from it yet: the 6-hour limit and the explorer's refresh cover those.

### Lineage across connections

A source outside the database can be followed into the connection that holds
it, and an object can be asked who reads it from other connections. The case
that drives it is Power BI and its sources: a semantic model's table reads a
SQL Server, Databricks, PostgreSQL… table, and the model feeds reports and
dashboards. In the lineage of an object, a grey source card opens a panel that
resolves it: the source's engine, server and database are normalized into a key
(`dbine_core::SourceKey`: case, `localhost`/`.`/the machine name, default
ports, SQL Server `server\instance` and `server,port`, Azure and Fabric hosts,
Databricks workspaces, Snowflake accounts, Oracle `host:port/service`) and
compared with the saved connections. One match: **Ver su linaje en…** replaces
the grey card with the real object and loads what it uses, level by level. Several:
a picker, remembered (`lineage_links`, local to the machine). None: **Crear
conexión desde la fuente…** opens the connection form with the engine, host and
database filled in (no credentials). **Desvincular** removes a saved link.

The switch **Incluir otras conexiones** (off by default) asks the other
direction: it reads the models of every saved Power BI connection, takes the
external sources of their tables and adds to the right of the object the Power
BI tables that read it. Their **+** loads the model and the reports and
dashboards that read it. The result of each model is kept 15 minutes
(**Buscar de nuevo** reads it again); a connection that isn't connected says so
instead of failing.

**Faster over a large tenant: the admin scanner API.** Reading a model's sources
opens the model (its definition), which is slow when a tenant has hundreds of
them. Before the search reads any model, DBine asks Power BI's admin scanner API
where every model reads from, with no model opened:
`POST /v1.0/myorg/admin/workspaces/getInfo?datasourceDetails=true` (up to 100
workspaces per scan, taken from the models the connection lists; "My workspace"
models are not covered), `GET …/scanStatus/{id}` until it succeeds and
`GET …/scanResult/{id}`. It is read-only and asks for no new scope. The
contract carries it as `LineageScope::tenant_sources` on `lineage_graph` (the
graph's `objects` are the models the scan covers, its `external` their data
sources), so no new `Session` call exists; a driver or a host that doesn't know
the flag answers as before and the search reads every model.

The scanner names each data source's **server and database, not the tables**,
so it is a pre-filter, not the answer: a model can only read an object of a
connection if one of its sources points to that connection's server and
database, so a model whose every source is decided and none is the connection's
(canonical `SourceKey`, same matching as the grey cards) is not opened. Only
what survives is read one by one, through the usual per-model path. A model is
always read when the scan doesn't cover it, lists no source, has a source with
no server, a file, or an engine whose key isn't trusted for this (anything but
SQL Server, PostgreSQL, MySQL, Snowflake and Databricks), or when its sources
are already stored. For an Enterprise connection the scan's sources are
resolved by the server first (one batch); if that fails, nothing is left out.
The scan is kept 15 minutes in memory and 6 hours on disk (`lineage_scan`,
cleared with the lineage); the warm-up after connecting asks it once.

It needs the Power BI tenant admin right and a token with `Tenant.Read.All` (or
a service principal the tenant setting allows). The browser sign-in does not ask
that scope, so for most users Power BI answers 401 or 403: the search then
reads the models one by one, as before, and adds one note ("la API de
administración de Power BI no está disponible para este usuario: se leen los
modelos de a uno"). The refusal is remembered for 15 minutes in memory, so the
admin API is not asked again on every search. The scanner never makes a search
fail.

Reports and dashboards come from the Power BI REST API (reports and dashboards
of the model's workspace, and a dashboard's tiles): a dashboard shows once per
path to the model, through a report or straight from a tile. The contract
carries them as `LineageGraph::consumers` and `DependencyReport::external_users`
(**what outside the database reads an object**, the other direction of `external`).

DBine Enterprise: its connections hold no server, so the client asks the
Enterprise server which connections this person may use for a source (engine,
server, database). The answer comes with permissions applied, and holds no host
or credential.
- **One request per lineage.** `POST /api/v1/desktop/resolve-sources` resolves
  up to 200 sources at once, audited as one `source_resolve` event.
- **Older servers.** A server without it answers 404. The client then asks
  `POST /api/v1/desktop/resolve-source`, one source per request, four at a time.
- **Which candidate wins.** The user's link comes first, then the saved
  connections, then Enterprise's. When nothing matches, the connection the
  lineage makes for the source is used. An Enterprise failure (signed out,
  unreachable, an older server) adds no candidate and is not an error.

**Incluir otras conexiones** also works from an Enterprise connection, which
has no server of its own to match. It resolves the sources of the Power BI
models in one batch and shows the tables whose source resolves to this managed
connection. Signed out, it says to sign in.

| What | State |
|---|---|
| Power BI semantic model, reports and dashboards (same workspace) | Implemented; unit-tested against fixtures, **not against a real tenant** |
| Reports in other workspaces that read a shared model | Not listed: only the model's own workspace is read |
| Searching from a SQL object across Power BI models | A background search never opens a sign-in or a consent: a model that needs the Fabric definition API (`SemanticModel.ReadWrite.All`) is read without it unless that permission is already granted, and a note says how many models were left that way. Opening the model once from the explorer grants it |
| Reports and dashboards with a browser sign-in | The sign-in asks `Dataset.Read.All`, `Workspace.Read.All` and `Capacity.Read.All`, not `Report.Read.All` / `Dashboard.Read.All`: Power BI answers 401 on them, and the lineage shows a note (and draws everything else) instead of failing. A client with `.default` (Azure CLI) reads them |
| Sources that are files, SharePoint, web or ODBC | Have no server: nothing to follow |
| Short host and its FQDN (`srv` / `srv.corp.local`) | Not matched automatically (it would need DNS): link it once by hand |
| Who reads an object from other connections | Only Power BI connections are scanned in this version. The search reads each model's sources only (not its reports and dashboards), as many models at a time as **Settings › General** says (`lineage_scan_parallel`, 4 by default, 1 to 16; the background warm-up uses it too), at most 3 minutes per model and 15 in all by default (`lineage_model_timeout_secs`, `lineage_search_budget_secs`): what isn't read by then is left out with a note, and the models already read are kept (15 minutes in memory, 6 hours on disk), so searching again goes on from there |
| Power BI admin scanner API (pre-filter) | Implemented; unit-tested against a fake service, **not against a real tenant** (see below) |
| A Power BI connection that needs its password | Noted as "necesita conectarse primero": it has to be opened before |
| DBine Enterprise resolution | Single and batch endpoints tested against the real Enterprise server (PostgreSQL); the desktop's HTTP calls and the 404 fallback have no automated test (they need a signed-in session) |
| Who reads an Enterprise connection's objects | Works when the server has the batch endpoint, or falls back one by one; needs the person signed in |

## Disable and enable indexes

Right click on an index (in the explorer or in the **Indexes** tab) ›
**Disable index…**; if it is already disabled, **Enable index…**. The dialog
shows the engine's statement and what is worth knowing beforehand, and runs
as a task (like **Drop index…**). A disabled index stays defined but the
optimizer does not use it: the explorer and the tab mark it **disabled** and
never as "unused". The contract is in `crates/dbine-driver/src/lib.rs`
(`Driver::supports_index_toggle` and `Driver::index_toggle_script`) and the
state in `IndexUsage::disabled`. It is not part of the structure
(`IndexDef`): **Compare schemas** sees no difference between an enabled and
a disabled index.

| Engine | Disable | Enable | Notes |
|---|---|---|---|
| SQL Server, Azure SQL Database | `ALTER INDEX … DISABLE` | `ALTER INDEX … REBUILD` | It stops being maintained and frees its space; enabling it rebuilds it in full. The clustered index leaves the table inaccessible, and the primary key's or a UNIQUE disables the foreign keys that point to it (they do not come back by themselves). |
| MySQL 8, Aurora MySQL, Cloud SQL para MySQL, TiDB, OceanBase (MySQL) | `ALTER TABLE … ALTER INDEX … INVISIBLE` | `… VISIBLE` | It is still maintained. The primary key (the implicit one too) cannot. OceanBase untested against a server. MySQL 5.7 rejects the statement. |
| MariaDB | `… IGNORED` | `… NOT IGNORED` | Since 10.6. A MariaDB database connected as "MySQL" receives MySQL's syntax and rejects it. |
| Oracle, Oracle Autonomous Database | `ALTER INDEX … INVISIBLE` | `ALTER INDEX … VISIBLE` | Not UNUSABLE: it stays maintained and still guarantees uniqueness (the primary key's too). An UNUSABLE index is marked disabled and enabling it rebuilds it, by partitions if needed. Those of IOT and cluster tables cannot. |
| Firebird | `ALTER INDEX … INACTIVE` | `ALTER INDEX … ACTIVE` | Activating it rebuilds it. Constraint indexes (PRIMARY KEY, FOREIGN KEY, UNIQUE) cannot. |
| CockroachDB | `ALTER INDEX t@ix NOT VISIBLE` | `… VISIBLE` | Since 22.2. The primary key cannot. |
| MongoDB | `hideIndex` | `unhideIndex` | Since 4.4 (`collMod`). The `_id_` index cannot. |
| IBM Informix, GBase 8s (ODBC) | `SET INDEXES … DISABLED` | `… ENABLED` | Untested against a server. It is not maintained while disabled; enabling it rebuilds it. |
| SAP MaxDB (ODBC) | `ALTER INDEX … DISABLE` | `… ENABLE` | Untested against a server. |

### Engines without disabling indexes

The option does not appear (`supports_index_toggle` is false) where the
engine has no native way to turn an index off without dropping it:

- **HelixDB**: an index is created, dropped, or its build retried or aborted
  (`create_index`, `drop_index`, `retry_index_operation`,
  `abort_index_operation`); an active index can't be turned off.

- **PostgreSQL and its family** (PostgreSQL, TimescaleDB, YugabyteDB,
  KingbaseES, AlloyDB para PostgreSQL, Amazon Aurora PostgreSQL, Cloud SQL para PostgreSQL, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres,
  openGauss, Greenplum, Apache Cloudberry, Greengage DB, Amazon Redshift,
  Amazon Aurora DSQL, H2 (servidor PostgreSQL), Materialize, RisingWave,
  Yellowbrick): there is no supported way; marking the index as invalid by
  touching `pg_index` by hand is not reasonable to offer. **Babelfish for
  PostgreSQL** does not accept `ALTER INDEX … DISABLE` either.
- **SQLite, libSQL / Turso, DuckDB, Archivos dBase (DBF), Microsoft Access,
  LanceDB**: no index state; they are only created and dropped.
- **Faiss**: the index is the table itself (its file); it can't be switched
  off, only made again.
- **IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS, SAP ASE
  (Sybase), SAP SQL Anywhere, SAP HANA, Teradata, Actian Ingres, Actian Zen
  (Pervasive PSQL), Mimer SQL, CUBRID, Altibase, InterSystems IRIS,
  InterSystems Caché, Progress OpenEdge, NuoDB, MonetDB, OpenLink Virtuoso,
  Machbase, Ocient, Exasol, IBM Netezza, Vertica, ODBC (genérico)**: no
  statement to disable an index (or no user indexes). CUBRID 10 might have
  `INVISIBLE`: pending verification.
- **Dameng (DM)**: pending; it probably accepts `ALTER INDEX … INVISIBLE`,
  with neither the syntax nor where the state is read verified.
- **SingleStore, StarRocks, Apache Doris, VeloDB, Databend, GreptimeDB,
  ClickHouse, Timeplus Proton, Apache Phoenix, CrateDB, Apache Ignite 2,
  Apache Ignite 3, Arrow Flight SQL, Dremio, Snowflake, Google BigQuery,
  Google Cloud Spanner, Databricks SQL, Azure Databricks**: indexes (or sort
  keys, skip indexes) are only created and dropped.
- **FerretDB**: rejects `hidden` (tested against `dbine-test-ferretdb`).
  **Amazon DocumentDB**: it has no hidden indexes (according to AWS
  documentation, untested).
- **Power BI**: VertiPaq has no indexes to disable.
- **Apache Cassandra, ScyllaDB, Amazon Keyspaces, Couchbase, CouchDB, Azure
  Cosmos DB, Amazon DynamoDB, Neo4j, Memgraph, OrientDB**: no way to turn a
  secondary index off without dropping it.
- **Qdrant**: a payload index can only be dropped (and made again); there is
  no state to turn off.
- **Chroma**: a metadata key's index is set when the collection is made and never changes.
- **Pinecone**: the metadata fields indexed for filtering are declared when the
  index is made, and there is no state to turn off.
- **Milvus**: an index can only be dropped (and made again); there is no state to turn off.
- **Ahnlich, Ahnlich AI**: predicate and algorithm indexes can only be
  dropped and made again; there is no state to turn off.
- **Weaviate**: a property's inverted indexes are set when the property is
  made; there is no state to turn off and on again.

### Tested against real servers

Each test creates a table with an index, disables it with the driver's
script, checks that `index_usage` marks it disabled and that the table can
still be queried, enables it and checks that it comes back:

- `crates/drivers/sqlserver/tests/index_toggle.rs` (SQL Server 2022,
  `dbine-test-sqlserver`).
- `crates/drivers/mysql/tests/index_toggle.rs` (MySQL 8.4, MariaDB 11.8,
  TiDB 7.5 and 8.5): in addition, the primary key is rejected.
- `crates/drivers/oracle/tests/index_toggle.rs` (Oracle 23ai Free): in
  addition, the invisible primary key index still rejects duplicates
  (ORA-00001), an UNUSABLE index is rebuilt on enabling (by partitions too)
  and that of an IOT table is rejected.
- `crates/drivers/firebird/tests/index_toggle.rs` (Firebird 5): the primary
  key is rejected and a named UNIQUE constraint is rejected by the server.
- `crates/drivers/postgres/tests/index_toggle.rs` (CockroachDB 26.3): the
  primary key is rejected.
- `crates/drivers/mongodb/tests/index_toggle.rs` (MongoDB 7 and FerretDB 2):
  `_id_` is rejected; FerretDB does not offer the option and the server
  rejects `hideIndex`.

## Run on several databases

In the query editor, **Run on several databases…** runs the code (or the
selection) on several databases of the same connection and gathers the
results. The dialog lists the connection's databases with a filter that
accepts `*` (for example `*tenant-n*`), **All** / **None** over what the
filter shows, and remembers the last choice per connection; the first time,
the tab's database comes selected. Each database runs in its own session
(never the explorer's), 4 at a time, split like the engine's normal run
(statement by statement, batch by batch or whole) and with the same maximum
rows per database. It runs as a task: it continues in the background and is
cancelled from the dialog or the **Tasks** panel (no further database
starts and those running are interrupted, like the editor's Cancel).

- **Safety**: a read-only connection still rejects anything that is not a
  read. If the code is not read-only (the same classification as the
  read-only guard), or the engine is not SQL and it cannot be verified, it
  asks for confirmation saying how many databases it will run on. It never
  runs by itself.
- **Power BI**: each model is a database, so a DAX query runs on several
  models. A script of `DEFINE` / `EVALUATE` units counts as a read and asks no
  confirmation; the driver's `GRANT`, `REVOKE`, `RENAME` and `ALTER` commands
  count as writes and do.
- **Results**: if the first result of each database that finished well has
  the same columns (case-insensitive), a single grid is shown with a first
  column `database`; it is exported and copied like any grid (the loaded
  rows). Otherwise, one result tab per database. **Messages** has the
  summary per database: rows and time, or the error.
- The command is `run_multi_db` / `cancel_multi_db`
  (`src-tauri/src/commands/multi_db.rs`) and uses only `Session::execute`:
  it works in all engines with several databases.

### Engines without running on several databases

The action does not appear where the engine has a single database
(`DriverInfo::databases_label` empty: the explorer shows the objects
directly under the connection). Reason in all of them: a single database.

- **Files**: SQLite, libSQL / Turso, Archivos CSV / Parquet / JSON, Archivos dBase (DBF), Microsoft Access.
- **SQL**: Firebird, Amazon Aurora DSQL, H2 (servidor PostgreSQL), CrateDB,
  Apache Phoenix, Apache Ignite 2, Apache Ignite 3, Apache Calcite Avatica,
  HeavyDB (OmniSciDB), Manticore Search, Dameng (DM).
- **ODBC**: IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS,
  Teradata, Vertica, Exasol, SAP MaxDB, SAP SQL Anywhere, Actian Ingres,
  Actian Zen (Pervasive PSQL), Altibase, CUBRID, InterSystems IRIS,
  InterSystems Caché, Mimer SQL, MonetDB, NuoDB, Ocient, Machbase, Progress
  OpenEdge, SQream DB, Apache Hive, Apache Impala, Apache Kyuubi, Spark
  Thrift Server, Cloudera CDP (Hive por HTTP), Oracle NetSuite
  (SuiteAnalytics Connect).
- **NoSQL and search**: Amazon DynamoDB, Amazon Neptune, Elasticsearch,
  OpenSearch, Open Distro for Elasticsearch, Apache Solr, etcd, ksqlDB,
  Qdrant, Weaviate (their collections live right under the server), LanceDB (its
  tables live right under the directory or URI), Faiss (a folder of index files,
  one database `default`), Ahnlich and Ahnlich AI (their
  stores live in schemas right under the server), HelixDB (one graph per
  server or Helix Cloud database: its labels live right under it).
- **Time series**: KDB+ (a kdb+ process is one tree of namespaces).

### Tested against real servers

SQL Server (`dbine-test-sqlserver`) and PostgreSQL (`dbine-test-postgres`):
three databases with the same table are gathered into one grid with
`database`; with a fourth with different columns, one result per database
remains; a database without the table reports its error and the others are
still gathered; on a read-only connection a `DELETE` is rejected (tested on
SQL Server)
(`cargo test -p dbine --lib multi_db -- --include-ignored`).

## Integrated authentication (Windows / Kerberos)

Sign in with the domain account instead of a database user
([`integrated-authentication.md`](integrated-authentication.md)).

| Engine | What there is |
|---|---|
| SQL Server | **Windows: current user**: SSPI on Windows (NTLM), Kerberos with the session's ticket on macOS and Linux. **Windows: domain username and password** (NTLMv2): on Windows, macOS and Linux. |
| MongoDB | **Kerberos (GSSAPI)** with the session's ticket (SSPI on Windows). Requires MongoDB Enterprise. |
| Engines through ODBC (Db2, Teradata, Hive, Impala, Spark, Vertica…) and generic ODBC | With the ODBC driver's attributes in **Additional attributes** (`Authentication=KERBEROS`, `AuthMech=1`, `Trusted_Connection=yes`…), which replace those of the same name. |

### Engines without integrated authentication

| Engine | Reason |
|---|---|
| SQL Server from macOS and Linux, with domain username and password | Pending. The client (tiberius) does NTLM outside Windows with `sspi-rs`, whose version pins a preliminary version of `crypto-bigint` incompatible with the SSH client's (russh). It is solved with a patch to DBine's copy of tiberius (`vendor/tiberius`) that uses its own NTLMv2 client, in Rust, on all platforms. In the meantime: **Windows: current user** with `kinit`. |
| Azure SQL Database, Microsoft Fabric | They have no Windows logins (local Active Directory): they use Microsoft Entra ID, including its integrated method (see [`integrated-authentication.md`](integrated-authentication.md#microsoft-entra-id-sql-server-azure-sql-database-microsoft-fabric)). |
| Babelfish for PostgreSQL | It has no Windows logins. |
| Oracle, Oracle Autonomous | The client is Oracle's thin client in Rust (`oracledb`), which only does the password login (O5LOGON). External authentication (`/`, wallet with credentials, Kerberos, operating system user) belongs to the client with Instant Client, which DBine does not use. The operating system user over the network (`REMOTE_OS_AUTHENT`) no longer exists since Oracle 21c anyway. |
| PostgreSQL and compatibles (TimescaleDB, AlloyDB, Cloud SQL, Aurora, EDB, YugabyteDB, CockroachDB, Greenplum…), Amazon Aurora DSQL | The client (tokio-postgres) rejects the server's GSSAPI and SSPI methods; there is no way to add them without rewriting its login. |
| MySQL, MariaDB, TiDB and compatibles | The client (mysql_async) does not have the `authentication_kerberos_client`, `authentication_windows_client` (MySQL Enterprise) or `auth_gssapi_client` (MariaDB) plugins. |
| SAP HANA | The client (hdbconnect) only does the username and password login. |
| Firebird | The Rust client only does SRP; Windows integrated security (`Win_Sspi`) belongs to the native fbclient library. |
| Cassandra, ScyllaDB | The Kerberos authenticator belongs to DataStax Enterprise; the client (scylla) does not bring it. |
| Neo4j | Bolt's `kerberos` scheme needs a server plugin and a ticket that DBine does not obtain yet. |
| ClickHouse, Trino, Elasticsearch, OpenSearch, Solr, Apache Phoenix, Apache Drill, Dremio, CouchDB, InfluxDB, ksqlDB | The server supports Kerberos over HTTP (SPNEGO) in some cases, but DBine's HTTP client does not negotiate SPNEGO. Pending. |
| Redis, etcd, Couchbase, OrientDB, Apache IoTDB, TDengine | The engine has no Windows or Kerberos authentication. |
| Arrow Flight SQL | The protocol only defines username and password or a token. |
| BigQuery, Spanner, Snowflake, Databricks, Athena, DynamoDB, Cosmos DB and other cloud services | They use the cloud identity (service accounts, IAM, tokens), not the domain's. |
| SQLite, DuckDB, libSQL and other local-file engines | There is no server to authenticate to. |
| Power BI | It signs in only with Microsoft Entra ID (browser, service principal, managed identity, default credential or a token): see [Cloud sign-in](#cloud-sign-in-aws-iam-google-cloud-iam-entra-id). |

### Tested

- Unit: each mode builds the correct tiberius authentication (SQL, current
  user, NTLM), which fields the form shows in each mode, that Azure SQL,
  Fabric and Babelfish do not offer Windows, the Kerberos messages, MongoDB's
  GSSAPI login and the ODBC attributes that replace the preset's.
- Against real servers: the SQL Server username login stays the same
  (`dbine-test-sqlserver`) and so does MongoDB's with username and password
  (`dbine-test-mongodb`).
- **Not tested end to end**: there is no test Active Directory domain, so the
  current user (SSPI and Kerberos), NTLM and MongoDB's Kerberos were not
  tested against a real server.

## Cloud sign-in (AWS IAM, Google Cloud IAM, Entra ID)

A token that DBine makes before every connection and reconnect instead of
a password ([`cloud-authentication.md`](cloud-authentication.md)).

| Engine | What there is |
|---|---|
| PostgreSQL | **AWS IAM** (RDS for PostgreSQL), **Google Cloud IAM** (Cloud SQL by IP), **Microsoft Entra ID** (Azure Database for PostgreSQL). |
| Amazon Aurora PostgreSQL | **AWS IAM**. |
| Cloud SQL for PostgreSQL | **Google Cloud IAM** (Cloud SQL login token). |
| AlloyDB for PostgreSQL | **Google Cloud IAM** (OAuth access token). |
| MySQL | **AWS IAM** (RDS for MySQL), **Google Cloud IAM** (Cloud SQL by IP), **Microsoft Entra ID** (Azure Database for MySQL). |
| MariaDB | **AWS IAM** (RDS for MariaDB). |
| Amazon Aurora MySQL | **AWS IAM**. |
| Cloud SQL for MySQL | **Google Cloud IAM**. |
| Amazon Aurora DSQL | Already signs in with IAM (its own driver, AWS SDK). |
| SQL Server, Azure SQL Database, Microsoft Fabric | Already have Microsoft Entra ID, with more methods ([`integrated-authentication.md`](integrated-authentication.md#microsoft-entra-id-sql-server-azure-sql-database-microsoft-fabric)). |
| Power BI (semantic models) | **Microsoft Entra ID** is the only sign-in: the browser (PKCE, with DBine's app, the Azure CLI client or your own), a service principal's secret or certificate (PEM or PFX, a client assertion signed with PS256), the default chain and managed identity, or a pasted token. Details, scopes and tenant settings in [`cloud-authentication.md`](cloud-authentication.md#power-bi-and-fabric-semantic-models-entra-id). |
| BigQuery, Spanner, Athena, DynamoDB, Cosmos DB, Snowflake, Databricks and other cloud services | They already use the cloud identity in their own form (service accounts, AWS profiles, Entra ID). |

### Engines without cloud sign-in

| Engine | Reason |
|---|---|
| Amazon Redshift | Pending. Its IAM sign-in isn't a locally signed token: the credentials come from a call to the Redshift API (`GetClusterCredentials`, or `GetCredentials` in Redshift Serverless), which the PostgreSQL driver has no AWS client for. In the meantime, paste the temporary password those calls return. |
| Azure Cosmos DB for PostgreSQL | Pending. It takes Entra ID tokens for another audience (`https://token.postgres.cosmos.azure.com`); the PostgreSQL option asks for Azure Database for PostgreSQL's. |
| Oracle, Oracle Autonomous | Pending. The thin client DBine uses (`oracledb`) only does the password login (O5LOGON); OCI IAM database tokens also need the client to prove it holds the token's key. |
| MongoDB (Atlas with AWS IAM) | Pending. It is a SASL mechanism of its own (`MONGODB-AWS`, a signed STS request), not a token as the password; the MongoDB client has it behind a feature DBine doesn't build yet. |
| Redis (Amazon ElastiCache / MemoryDB with IAM, Google Memorystore with IAM, Azure Cache for Redis with Entra ID) | Pending. Each one takes a token as the `AUTH` password (an ElastiCache SigV4 token, a Google or Entra ID access token); the Redis driver doesn't make them yet. |
| Elasticsearch, OpenSearch (Amazon OpenSearch Service with IAM) | Pending. Every HTTP request is signed with SigV4 (no login token); the driver's HTTP client doesn't sign requests yet. |
| Cassandra (Amazon Keyspaces with IAM) | Pending. It takes SigV4 through its own authenticator (`SigV4AuthProvider`), which the client (scylla) doesn't bring. |
| TiDB, OceanBase, SingleStore, StarRocks, Doris, VeloDB, Databend, GreptimeDB, Manticore and the other MySQL-protocol engines | The engine or its managed service has no cloud IAM database sign-in. |
| CockroachDB, YugabyteDB, TimescaleDB, Greenplum, EDB, KingbaseES and the other PostgreSQL-protocol engines | Same: no cloud IAM database sign-in (their managed services use passwords or certificates). When one is deployed on RDS or Azure as plain PostgreSQL, the PostgreSQL engine offers it. |
| SQLite, DuckDB, libSQL and other local-file engines | There is no server to sign in to. |
| The other engines (ClickHouse, Neo4j, Couchbase, CouchDB, Firebird…) | The engine or its managed service has no token sign-in tied to an AWS, Google or Entra ID identity. |

### Service principal certificates

A Microsoft Entra ID service principal can prove itself with a certificate
instead of a secret: a client assertion signed with the certificate's key
([`cloud-authentication.md`](cloud-authentication.md#service-principal-certificate)).

| Engine | What there is |
|---|---|
| Power BI (semantic models) | **Service principal (certificate)** (PEM, encrypted PEM or PFX), and `AZURE_CLIENT_CERTIFICATE_PATH` / `AZURE_CLIENT_CERTIFICATE_PASSWORD` in the default credential. |
| SQL Server, Azure SQL Database, Microsoft Fabric (`entra_sp`, `entra_default`) | **Explicit pending item**: the service principal takes the client secret only, and the default chain reads `AZURE_CLIENT_SECRET` only, not `AZURE_CLIENT_CERTIFICATE_PATH`. The assertion signing lives in the Power BI driver (`crates/drivers/powerbi/src/auth/certificate.rs`); it has to move to a crate both drivers use, and the SQL Server driver needs the certificate fields. |
| Azure Databricks (`entra_sp`) | **Explicit pending item**: the Entra ID service principal takes the client secret only, for the same reason; the Databricks driver needs the certificate fields too. |

### Tested

- Unit: SigV4 presigning against the AWS signing test suite, RDS tokens
  identical to the AWS CLI's, region parsing, `~/.aws` profiles and
  `credential_process`, the CLIs' output, the fields each variant offers and
  the refusal over an unverified server.
- Against real servers: the password sign-in stays the same
  (`dbine-test-postgres`, `dbine-test-mysql`, `dbine-test-mariadb`).
- On this machine: Azure CLI returns an `oss-rdbms` token and its identity.
- **Not tested end to end**: there are no RDS, Cloud SQL, AlloyDB or Azure
  databases in the test environment.
- Power BI: unit tests of the scopes per connection, the cloud table and host allowlist, the account binding and the consent errors, with fake token endpoints. Service principal certificates: fixtures made with OpenSSL and macOS's LibreSSL (PEM, PKCS#1, encrypted PKCS#8 with PBKDF2 over HMAC-SHA-256 and HMAC-SHA-1, AES and 3DES, PFX and legacy PFX, and the refused PBES1 and PKCS#12 PBE keys), the assertion checked against the certificate's public key, and the thumbprint in an `AADSTS700027` refusal, also in the default credential's list. **Not tested end to end**: no Power BI tenant was available, so DBine's app, the Azure CLI client's sign-in, service principals, managed identity and the sovereign clouds were not tried.

## Passwords from a command or a secret manager

Every secret field of every engine (password, API key, token, service-account
key) and the SSH tunnel's password and key passphrase can come from a
command, 1Password, HashiCorp Vault, AWS Secrets Manager, Azure Key Vault,
Google Secret Manager, a KeePass database or Zoho Vault
([`secret-sources.md`](secret-sources.md)). The value is
resolved by DBine before the driver gets the connection's settings, so no
engine is left out: the engines without secret fields (local files without
encryption, servers without authentication) simply have nothing to fill.

### Tested

- Unit tests of each provider (request building, SigV4 against AWS's test
  suite, responses and errors), JSON keys, the command's time limit, stderr
  handling and the confirmation of definitions that came from elsewhere.
- HashiCorp Vault in dev mode (`dbine-test-vault`, KV v2 and v1), AWS Secrets
  Manager on LocalStack (`dbine-test-localstack`), Azure Key Vault on Lowkey
  Vault (`dbine-test-lowkey-vault`), 1Password and Google with fake `op` and
  `gcloud` and a local HTTP server.
- KeePass: KDBX 4 databases written by the tests (Argon2d and Argon2id; AES,
  ChaCha20 and Twofish; with and without a key file) and KDBX 3.1 files
  written by other KeePass programs. Zoho Vault: decryption against vectors
  made with Zoho's own web crypto, and the whole flow against a mock of its
  API (no live Zoho account).
- End to end: a PostgreSQL connection (`dbine-test-postgres`) whose password
  comes from a command, from a KeePass file (the user too) and from Vault.

## Processes

The Monitor's process list ([`processes.md`](processes.md)). Each engine
fills it with what it reports; there are three separate capabilities:
listing, cancelling another session's query (the session stays open) and
ending the session (its transaction is rolled back).

**List processes:** PostgreSQL and the engines that keep `pg_stat_activity`
(TimescaleDB, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu,
KingbaseES, openGauss, Greenplum, Cloudberry, Greengage, YugabyteDB),
CockroachDB, Redshift, Yellowbrick, Materialize, RisingWave, CrateDB, H2,
Denodo, Aurora DSQL; MySQL, MariaDB, Aurora MySQL, TiDB, OceanBase,
SingleStore, StarRocks, Doris, VeloDB, Databend, Manticore, GreptimeDB; SQL
Server, Azure SQL, Fabric and Babelfish; Oracle, SAP HANA, Firebird;
MongoDB, FerretDB, DocumentDB, Elasticsearch, OpenSearch, Qdrant, Pinecone, Milvus, Ahnlich, Ahnlich AI, Couchbase,
CouchDB, Cassandra, ScyllaDB, OrientDB; Redis, Valkey, Dragonfly, Neo4j,
Memgraph, Amazon Neptune, InfluxDB 1 and 3, IoTDB, TDengine, ksqlDB;
ClickHouse, Trino, Presto, Starburst, Drill, Dremio, Databricks, Snowflake,
BigQuery, Athena and Spanner; and, through ODBC, Db2 LUW, Db2 for i, Sybase
ASE, SQL Anywhere, Teradata, Vertica, Exasol, Netezza, Dameng and Altibase.

**Cancel another session's query:** all of the above except those in the
table below (SQL Server and its family, Cassandra and ScyllaDB, InfluxDB 3,
Dragonfly, Denodo, FerretDB, Sybase ASE, SQL Anywhere, Teradata, Netezza and
Altibase). Each engine uses its native form: `pg_cancel_backend`, `KILL
QUERY`, `ALTER SYSTEM CANCEL SQL`, `killOp`, `CLIENT UNBLOCK`,
`TERMINATE TRANSACTION`, `WLM_CANCEL_ACTIVITY`, `INTERRUPT_STATEMENT`, etc.
In Neo4j, Memgraph, ksqlDB and CouchDB "cancel" has a different scope (it
rolls back the transaction, pauses the persistent query, only stops
transient replications): it is in [`processes.md`](processes.md#by-engine).

**End the session:** those that appear in [Locks](#locks) with "Terminating
sessions", SQL Server and its family (also Fabric and Babelfish), Netezza,
Redis, Valkey and Dragonfly (`CLIENT KILL`), Firebird, OrientDB and
Snowflake (the chosen query's session). TDengine, ClickHouse, Trino, Presto,
Starburst, Drill, Dremio, Databricks, BigQuery, Athena, Spanner, Couchbase,
Elasticsearch, OpenSearch, Qdrant, Pinecone, Milvus, Ahnlich, Ahnlich AI, Weaviate, CouchDB, InfluxDB, IoTDB, ksqlDB, Memgraph,
Neptune, Db2 for i, Teradata, Altibase, Manticore and GreptimeDB do not end
sessions (or have no sessions to end).

**Tests:** there are tests against a real server (each driver's
`tests/processes.rs`, run with the `DBINE_TEST_<ENGINE>_URL` variable and
skipped without it) for each engine's own drivers. The ODBC variants (Db2
LUW, Db2 for i, Sybase ASE, SQL Anywhere, Teradata, Vertica, Exasol,
Netezza, Dameng and Altibase) have no test of this kind: they were written
following the vendor's documentation and are verified with simulated
responses.

| Engine | What is missing | Reason |
|---|---|---|
| SQL Server, Azure SQL, Fabric | Cancel the query | `KILL` is the only thing that exists: it closes the session and rolls back its transaction; there is no way to stop the statement and keep the session. |
| Babelfish | Cancel the query | Babelfish does not allow stopping another session's query from T-SQL: only terminating it (`KILL`), which closes the session. |
| Fabric | Statement text | The warehouse views cannot be joined with `dm_exec_sql_text`. |
| Cassandra, ScyllaDB | Cancel and end | CQL cannot stop another client's request or close its connection. The list is the coordinator node's (local virtual tables); Cassandra 4.0 or later (`system_views`), and running queries since 4.1. ScyllaDB only lists connections. |
| Amazon Keyspaces | Everything | Amazon Keyspaces does not expose its connections or running queries. |
| Chroma | Everything | Its API has no sessions, running requests or background jobs to list, and no call to stop one: each HTTP request is independent. |
| InfluxDB 3 | Cancel | It has no `KILL QUERY` or an API to stop another client's query. |
| InfluxDB 2 (Flux) | Everything | No API lists or stops other clients' queries. |
| Dragonfly | Cancel | It has no `CLIENT UNBLOCK`: another client's blocking command cannot be interrupted without closing its connection. It does not report command or user either. |
| Denodo | Cancel and end | VQL has no way to cancel a query: they are cancelled from Diagnostic & Monitoring Tool or through JMX. |
| FerretDB | Cancel and end | It lists its sessions (PostgreSQL backends) with little detail and has no `killOp`. |
| Amazon Neptune | End | It only has running queries (`/openCypher/status`) and cancels them with `cancelQuery`; there are no sessions. |
| Sybase ASE | Cancel | ASE only ends a whole session (`KILL`). The batch text comes from the MDA tables (`monProcessSQLText`) and only if monitoring is on. |
| SQL Anywhere | Cancel | There is no cancellation of another connection's request, only `DROP CONNECTION`. |
| Teradata | Cancel, end and text | Aborting a request needs the PM/API host id, which SQL does not give. The text requires a `MonitorSQLText` call per session, which is why it is not shown. |
| Netezza | Cancel | A session can only be ended (`DROP SESSION`). |
| Altibase | Cancel | There is no cancellation through SQL. **Pending**: ending sessions (not implemented; the statement Altibase offers still has to be confirmed). |
| Db2 for i | End | **Pending**: it cancels with `QSYS2.CANCEL_SQL`, but ending the job is not implemented (its lock views differ from Db2 LUW and could not be validated). |
| Manticore, GreptimeDB | End | They only report running queries: `KILL` ends the query, there is no session to close. |
| Materialize, RisingWave, CrateDB | End | They cancel in their native way; ending sessions is not in these engines' lock views (see [Locks](#locks)). |
| TDengine | End | Its connections are taosAdapter's shared pool: closing one would cut other clients. |
| Spanner (emulator) | Everything | The emulator implements neither `SPANNER_SYS` nor `cancel_query`: there are no running queries to list. Real Spanner does. |
| Spanner, ClickHouse, Trino, Presto, Starburst, Drill, Dremio, Databricks, BigQuery, Athena, Couchbase, Elasticsearch, OpenSearch | End | Their protocol is HTTP/REST with no sessions the operator can close (Spanner's are a client pool): they list running queries or tasks, which can be cancelled. |
| Qdrant | Cancel (except shard transfers) and end | It lists the running optimizations, snapshot creations and recoveries, and shard transfers, all marked as system. Only a shard transfer can be aborted: the API can't stop an optimization or a snapshot, and Qdrant has no sessions. Optimizations and snapshots were run live on 1.20.2; shard transfers only exist in a cluster and have unit tests. |
| Pinecone | Cancel (except imports and conversions) and end | It lists its long tasks: the bulk imports and restore jobs in progress, the indexes that aren't ready (being created, scaled or deleted), the collections being made and the conversions. It has no sessions or queries: every request is on its own. Only an import (`DELETE /bulk/imports/<id>`) and a conversion can be cancelled. |
| LanceDB | Everything | It is embedded: there is no server with other clients' sessions to list, no queries to cancel and nothing to end. |
| Faiss | Everything | A library, not a server: there are no processes or queries of other clients to list or cancel. |
| Milvus | Cancel and end; a list of running requests | Milvus's REST API has no list of running requests and no call to stop a load, a build or an import, and it has no sessions. What it lists is its background work (collections loading, index builds with rows pending, bulk imports) and, with the management port, the query coordinator's tasks, compaction plans, index builds, import tasks and the connected SDK clients (idle). Live on 2.6.27. |
| Ahnlich, Ahnlich AI | Cancel and end | It lists the connected clients and since when (`LISTCLIENTS`), which are all there is to see: Ahnlich runs no work of its own a client can see, and its protocol has no call to disconnect a client or to cancel its commands. Live. |
| HelixDB | Everything | Its API doesn't list the queries running, can't cancel one from another request, and has no sessions. An index build is followed only with the operation id `create_index` returned. |
| Weaviate | Everything | Weaviate doesn't list the requests it is serving or let them be cancelled, and it has no sessions: each HTTP request is independent. What runs on its own (backups, the indexing queue) is in the Monitor and in Backups. |
| Solr | Everything | It keeps no list of queries or sessions: `/tasks/list` only sees, core by core, queries sent with `canCancel=true`. |
| Azure Cosmos DB, DynamoDB | Everything | They are stateless HTTP services: they expose neither sessions nor running queries. |
| etcd | Everything | It has no server sessions or a view of running requests: each request is independent (clients' "sessions" are leases) and another client's cannot be cancelled. |
| libSQL / Turso | Everything | Each Hrana request is independent and the server has no view or API to list or cancel them. |
| SQLite, DuckDB | Everything | They are embedded databases: there is no server with other clients' sessions to list or foreign queries to cancel. |
| Flight SQL | Everything | The protocol does not define how to list or cancel other clients' queries: it depends on the server. For Dremio or Apache Doris, the dedicated driver does list them. |
| Phoenix | Everything | Neither Phoenix nor HBase keeps a list that can be read or stopped, and the Query Server (Avatica) only knows its own connections. |
| Db2 for z/OS (ODBC) | Everything | It does not expose its threads through SQL: they are seen with `-DISPLAY THREAD`, IFI or OMEGAMON. |
| Spark Thrift Server, Kyuubi (ODBC) | Everything | They do not expose their sessions through SQL: they are seen in Spark's web interface. |
| Hive (ODBC) | Everything | HiveServer2 does not list its sessions through SQL: they are seen in its web interface (port 10002). |
| Actian Zen (ODBC) | Everything | It does not expose its sessions through SQL: they are seen in Zen Monitor. |
| Mimer SQL (ODBC) | Everything | It does not expose its sessions through SQL: they are seen with `sqlmonitor`. |
| NetSuite (ODBC) | Everything | SuiteAnalytics Connect is a read-only service: it does not report sessions. |
| Access, dBase (ODBC) | Everything | They are file databases without a server: they have no sessions to list. |
| Power BI | Everything | The REST APIs list no sessions or running queries and can't cancel one: they exist only on the XMLA endpoint (`DISCOVER_SESSIONS`, `<Cancel>`), which is out of scope. |
| Generic ODBC | Everything | The generic preset does not know the engine's session views: the engine's preset has to be used. |
| Informix, Cubrid, MonetDB, IRIS, OpenEdge, MaxDB, NuoDB, HeavyDB, Machbase, Ignite, Ignite3, Ocient, SQream, Ingres, Virtuoso, Impala (ODBC) | Everything | **Pending**, not impossible: DBine does not list these engines' processes yet. For each one, the query to its session views still has to be written (in the code the preset answers "this engine's processes aren't listed in DBine yet"). |

## Estimated time

The estimate next to the editor's clock ([`query-editor.md`](query-editor.md#estimated-time)) has three sources, and only the last two depend on the engine:

- **DBine's own history of the statement** (the median of the last 20 successful runs, or of the similar ones): **all engines**, because it is recorded from what the editor runs.
- **The engine's statistics**, read at the start of a run for statements DBine never ran there (`Session::statement_stats`): PostgreSQL and its family, SQL Server and Azure SQL, Oracle, and MySQL (and its Aurora and Cloud SQL flavours) from 8.0.4.
- **The progress the engine reports** for the running statement (`Session::statement_progress`, polled every 2 s once it has run 3 s): PostgreSQL and its family, SQL Server and Azure SQL, Oracle, MySQL, MariaDB (and their Aurora and Cloud SQL flavours).
- **Server jobs and scheduled tasks** show the median of their last 20 successful runs on every engine that lists their runs ([Server jobs](#server-jobs), [Scheduled tasks](#scheduled-tasks)); it adds nothing to the driver.

The PostgreSQL family is PostgreSQL, TimescaleDB, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry and Greengage. Both reads run on the Monitor's session, are read-only and report nothing, instead of an error, when the server refuses them (no view, no permission). The statistics cover every database or schema of the server: the call has no database.

**Tested:** unit tests for the SQL each driver builds and the parsing of its answers, and live tests (`tests/statement_eta.rs` in each driver, run by the live-engines job): PostgreSQL 16 (a `CREATE INDEX CONCURRENTLY` held by a writer reports its phase; `pg_stat_statements` gives the mean of three runs, also with other literals or another layout), SQL Server 2022 (the statistics, also for a statement the server parameterized itself; a `WAITFOR` reports no percent, and a positive percent is covered by unit tests only), Oracle 23ai (a long operation registered with `DBMS_APPLICATION_INFO.SET_SESSION_LONGOPS` at 0 % and then 25 % with 6 s left; `V$SQL`; a user without access to the `V$` views gets nothing, without an error), MySQL 8.4 (an `ALTER TABLE` stage from 0.2 % to 44.5 %; the statement digests) and MariaDB 11.8 (a copy to a temporary table, stage by stage; no statistics).

| Engine | Statistics (`statement_stats`) | Progress (`statement_progress`) |
|---|---|---|
| PostgreSQL family | `pg_stat_statements` mean time. The extension must be in the Monitor session's database. The statement is matched as written, then with its constants replaced, then by its tokens. | `pg_stat_progress_*` of the session's pid: `vacuum` from 9.6, `create_index` and `cluster` from 12, `analyze` and `basebackup` from 13, `copy` from 14. The percent is that of the current phase. |
| SQL Server, Azure SQL | `sys.dm_exec_query_stats` (`total_elapsed_time / execution_count`). Needs `VIEW SERVER STATE` (`VIEW DATABASE STATE` on Azure SQL). | `sys.dm_exec_requests` `percent_complete` and `estimated_completion_time`. Needs the same permission. Only operations that report it: backups, restores, `DBCC CHECKDB` and its kin, shrinks, `ALTER INDEX REORGANIZE`, rollbacks. |
| Oracle | `V$SQL` (`elapsed_time / executions`) found by `sql_id`, so only for the exact text the server received. Needs `SELECT_CATALOG_ROLE` or `SELECT ANY DICTIONARY`. | `V$SESSION_LONGOPS` of the running execution (11.2+): scans, sorts, hash joins and what a PL/SQL block reports with `DBMS_APPLICATION_INFO.SET_SESSION_LONGOPS`. |
| MySQL, Aurora MySQL, Cloud SQL for MySQL | Statement digests (`events_statements_summary_by_digest` by `STATEMENT_DIGEST`), from MySQL 8.0.4. | `performance_schema.events_stages_current` (`WORK_COMPLETED / WORK_ESTIMATED`), mainly InnoDB `ALTER TABLE`. **Off by default**: the `events_stages_current` consumer and the stage instruments must be enabled. |
| MariaDB | none | `information_schema.PROCESSLIST` `PROGRESS` per stage: `ALTER TABLE`, `LOAD DATA`, `CHECK` and `REPAIR TABLE`… Each stage counts the same in the percent. |

| Engine | What is missing | Reason |
|---|---|---|
| MariaDB | Statistics | MariaDB has no `STATEMENT_DIGEST` function, and its `DIGEST_TEXT` is normalized and cut at 1,024 bytes, so a statement can't be matched to it reliably. |
| MySQL before 8.0.4 | Statistics | `STATEMENT_DIGEST` doesn't exist before 8.0.4. |
| PostgreSQL family without `pg_stat_statements` | Statistics | The extension is optional and has to be created in the database; without it there is no statement history in SQL. |
| PostgreSQL before 9.6, 12, 13 or 14 | Progress of the commands whose view is newer | `vacuum` has its view from 9.6, `create_index` and `cluster` from 12, `analyze` and `basebackup` from 13, `copy` from 14. |
| Fabric (warehouse), Babelfish | Statistics and progress | They are not SQL Server's engine: they don't have `sys.dm_exec_query_stats` or the request's `percent_complete`. |
| Oracle without access to the V$ views | Statistics and progress | `V$SQL` and `V$SESSION_LONGOPS` need `SELECT_CATALOG_ROLE` or `SELECT ANY DICTIONARY`. |
| All the engines above | Progress for most statements | The engine only reports progress for some operations; an ordinary `SELECT` or `UPDATE` in PostgreSQL, MySQL and SQL Server reports none. The estimate is then DBine's own. |
| Engines of the PostgreSQL family not listed above (CockroachDB, Redshift, KingbaseES, openGauss…) and every other engine | Statistics and progress | Not read yet: DBine reads only the views above. These engines show the estimate from DBine's own history of runs. |
| Any | Estimate of a notebook cell with parameters | A cell's `sql` has the parameter values already written, so it would record a statement per value. It doesn't record, and shows no estimate from history. |

## Scheduled tasks

Scheduled tasks ([`scheduled-tasks.md`](scheduled-tasks.md)) work in **all engines**, with the nine step types: run a script, export to file, compare schemas, backup, document the database, run a notebook, AI agent, send an email and send a message. They add nothing to the driver: each step uses what the engine already offers for that function.

- **Run a script and Export:** as far as each engine's script execution and export go. Export always runs read-only.
- **Compare schemas:** as far as each engine's comparison goes, which does not change by being a task (see [Compare schemas](#compare-schemas)). The sync script is saved to a file and never run.
- **Backup:** the **Engine backup** only exists in engines that have their own backups (see [Backups](#backups)). The others offer only the **DBine copy**, so all engines can be backed up.
- **Document the database:** as far as the feature goes (see [Document the database](#document-the-database)); it runs in a read-only session.
- **Run a notebook:** as far as each engine's notebook cells go (see [`notebooks.md`](notebooks.md)): connection cells run with the engine's script execution and DataFrame SQL cells load any engine's rows. Tested with SQLite and DuckDB in the automated tests and live with PostgreSQL and SQL Server (`dbine-test-*`).
- **AI agent:** the MCP server's tools, so it reaches every engine as far as they go there: the catalog tools everywhere, `run_query` and `explain` without asking only where the server enforces reads (see [Server-enforced reads](#server-enforced-reads-mcp-and-the-ai-assistant)); elsewhere they need the user's approval like `execute`, which a run of the system scheduler asks of the open DBine and can't get with DBine closed, while approvals are on (Settings › AI). Tested with SQLite and a scripted model in the automated tests (scoping, limits, approvals on and off, in the app, from the scheduler with DBine open and closed, outputs and alerts); not with real providers in a scheduled run.
- **Send an email:** it does not use the driver, so it does not depend on the engine: it sends over SMTP with the server from **Settings › Mail**.
- **Send a message:** it does not use the driver, so it does not depend on the engine: it posts to Microsoft Teams, Slack, Telegram or ntfy over HTTPS. Tested with a local mock server in the automated tests (the request each channel builds, no redirects, secrets redacted); not against the real services.

Tested: the task steps have automated tests with SQLite databases (change approval, export, comparison, DBine copy, stop or continue on error). For the other engines there are no tests of the tasks themselves: each step uses the same code as the app's equivalent feature, with the support and the tests against servers listed in their sections.

Registration in the system scheduler (LaunchAgent, Task Scheduler, systemd or cron) and the notification were tested with the texts they generate in the automated tests; according to the code, the real execution against each operating system has no automated tests.

| Engine | What is missing | Reason |
|---|---|---|
| Those in the "What is missing and why" list of [Backups](#backups) | Engine backup | Without their own backups through SQL or the protocol, the step offers only the **DBine copy**. The reasons for each engine are in that section. |
| Power BI | Engine backup and DBine copy | A model has neither (see [Backups](#backups)): the backup step has nothing to do on it. Run a script (a DAX query), Export, Compare schemas (compare only), Document the database and Run a notebook work. |
| Those in the [Compare schemas](#compare-schemas) section with limits | What the comparison does not cover | The task compares the same as the feature; the limits and their reasons are in that section. |
| Connections that do not save their password | Unattended runs | The task reads the password from the system keychain; without a saved password there is no one to type it. |
| Any | **Only if…** in steps other than **Send an email** and **Send a message** | The task engine evaluates the condition in any step, but the interface only offers it in those two. Explicit pending item: offering it in the other step types. |
| Linux without systemd | Keychain access from cron | A task registered with `crontab` may not see the user's keychain; a user systemd timer does. |

## Server jobs

The work a server runs on its own on a schedule, listed under each connection's **Management** node in the explorer ([`server-jobs.md`](server-jobs.md)). Each engine contributes what its own scheduler has: DBine lists the jobs, their steps, their runs and the script that recreates them, and runs, stops, enables or disables a job where the engine allows it. The flags are decided per job (for example, from the user's privileges), so a row can offer an action that a given job refuses.

The contract is `Driver::supports_jobs` (the `jobs` capability) plus the session methods `jobs`, `job_detail`, `job_runs`, `job_script`, `run_job`, `stop_job` and `set_job_enabled`; the ones an engine lacks answer `Error::Unsupported`. A read-only connection never offers the three that change something.

✓ = offered, — = the engine has no way to do it (footnotes explain the cases that need one).

| Engine | What DBine lists | Run now | Stop | Enable / disable | History | Script |
|---|---|---|---|---|---|---|
| SQL Server, Azure SQL Managed Instance, SQL Server 2008 R2 / 2012 | SQL Server Agent jobs (through the Agent's own procedures) | ✓ | ✓ | ✓ | ✓ | ✓ |
| SQL Server Express | Jobs found in `msdb` | — ¹ | — ¹ | ✓ | ✓ | ✓ |
| Oracle, Autonomous Database | `DBMS_SCHEDULER` jobs, chains and their steps (`DBMS_JOB` before 19c) | ✓ | ✓ ² | ✓ | ✓ ² | ✓ |
| PostgreSQL and its managed variants, Greenplum, Greengage, Fujitsu Enterprise Postgres | pg_cron jobs | — ³ | — ³ | ✓ | ✓ ⁴ | ✓ |
| PostgreSQL with pgAgent | pgAgent jobs | ✓ ⁵ | — | ✓ | ✓ | ✓ |
| TimescaleDB | Background jobs and policies | ✓ | — | ✓ | ✓ ⁶ | ✓ |
| YugabyteDB | pg_cron jobs | — | — | ✓ | ✓ | ✓ |
| Apache Cloudberry | Built-in tasks (`pg_task`) | — | — | ✓ | ✓ | ✓ |
| CockroachDB | Schedules (backup, changefeed, row-level TTL, system) and changefeed jobs | ✓ ⁷ | ✓ | ✓ | ✓ | ✓ |
| openGauss | `DBMS_JOB` jobs | ✓ | — | ✓ | — ⁸ | ✓ |
| EDB Postgres Advanced Server | `DBMS_JOB` | ✓ | — | ✓ | ✓ | ✓ |
| EDB Postgres Advanced Server | `DBMS_SCHEDULER` | — ⁹ | — | ✓ | ✓ | ✓ |
| KingbaseES | `kdb_schedule` `DBMS_JOB` | ✓ | — | ✓ | ✓ | ✓ |
| KingbaseES | `kdb_schedule` `DBMS_SCHEDULER` | — ⁹ | — | ✓ | ✓ | ✓ |
| MySQL, Percona, Azure Database for MySQL, Aurora MySQL, Cloud SQL for MySQL, MariaDB | Event Scheduler events | — ¹⁰ | ✓ ¹¹ | ✓ | — ¹⁰ | ✓ |
| OceanBase (MySQL mode) | Event Scheduler events | — ¹⁰ | ✓ | ✓ | ✓ ¹² | ✓ |
| Apache Doris, VeloDB | Insert jobs and materialized-view jobs | ✓ ¹³ | ✓ | ✓ | ✓ | ✓ |
| StarRocks | Tasks and materialized-view refreshes | ✓ ¹⁴ | ✓ ¹⁴ | — ¹⁴ | ✓ | ✓ |
| Snowflake | Tasks and task graphs | ✓ | ✓ | ✓ | ✓ | ✓ |
| Databricks, Azure Databricks | Jobs (Jobs API 2.1) | ✓ | ✓ | ✓ | ✓ | ✓ |
| BigQuery | Scheduled queries (Data Transfer Service) | ✓ | — ¹⁵ | ✓ | ✓ | ✓ |
| ClickHouse (23.12+) | Refreshable materialized views | ✓ | ✓ | ✓ | ✓ ¹⁶ | ✓ |
| Timeplus Proton (3.0+) | Tasks | ✓ | — | ✓ | — ¹⁷ | ✓ |
| InfluxDB 2.x and Cloud | Tasks | ✓ | ✓ | ✓ | ✓ | ✓ |
| InfluxDB 1.x | Continuous queries | — | — | — | ✓ ¹⁸ | ✓ |
| InfluxDB 3 Core / Enterprise | Processing-engine triggers | — | — | ✓ | ✓ | ✓ |
| Elasticsearch | Transforms and watches | ✓ | — | ✓ | ✓ ¹⁹ | ✓ |
| OpenSearch, Open Distro | Transforms and alerting monitors | ✓ | — | ✓ | — | ✓ |
| Qdrant | Each collection's optimizer (system jobs) | ✓ (an empty optimizer `PATCH`) | — | ✓ (`max_optimization_threads` to `auto` or 0) | ✓ (the finished optimizations, kept in memory by the server) | ✓ |
| Pinecone | Serverless indexes' backup schedules, bulk imports, restore jobs and conversions of vector indexes into document indexes | — (a backup now is made from the Backups tab) | ✓ (imports and conversions) | ✓ (backup schedules) | ✓ (a schedule's backups) | ✓ |
| LanceDB | Four jobs per table (the first 100 tables): optimize, compact, prune and index | ✓ (not on LanceDB Cloud or Enterprise, which run this upkeep themselves) | — | ✓ prune only: it turns Lance's auto cleanup (`lance.auto_cleanup.*`) on or off | ✓ from the table's versions (not prune) | ✓ |
| Milvus | Per collection: its load, its compaction, its flush and its index builds; each bulk import as a job of its own, with its files as steps | ✓ (load, or reload the new segments of a loaded one; compact; flush) | — | ✓ (load: enabling loads and disabling releases; compaction: `collection.autocompaction.enabled`) | ✓ (compaction plans and index builds from the management port; imports from the server) | ✓ |
| Neo4j | APOC background jobs | — | ✓ ²⁰ | — | — | — |
| SAP HANA | Scheduler jobs (`SYS.SCHEDULER_JOBS`) | — | ✓ | ✓ | ✓ | ✓ |
| Db2 LUW | Administrative Task Scheduler tasks | — | — | — | ✓ | ✓ |
| Db2 for z/OS | Administrative scheduler tasks | — | ✓ | — | ✓ | ✓ |
| Db2 for i | `QSYS2.SCHEDULED_JOB_INFO` entries | — | — | ✓ | — | ✓ |
| Informix, GBase 8s | DB Scheduler tasks (`sysadmin`) | ✓ ²² | — | ✓ | ✓ | ✓ |
| SAP ASE | Job Scheduler jobs (`sybmgmtdb`) | ✓ | ✓ | ✓ | ✓ | — ²¹ |
| SAP SQL Anywhere | Events | ✓ | — | ✓ | — | ✓ |
| InterSystems IRIS, Caché | Task Manager tasks (read only) | — | — | — | ✓ | — |
| Hive 4, Cloudera Hive | Scheduled queries | ✓ | ✓ | ✓ | ✓ | ✓ |
| Vertica (11.1+) | Scheduled triggers of stored procedures | ✓ ²³ | — | ✓ | — | ✓ |
| Dameng (DM) | `SYSJOB` jobs and `DBMS_JOB` | ✓ | ✓ | ✓ | ✓ | ✓ |
| Altibase | Jobs (`SYSTEM_.SYS_JOBS_`) | — | — | ✓ | — | ✓ |
| OpenLink Virtuoso | Scheduled events | — | — | ✓ | — | ✓ |
| Couchbase Enterprise (7.0+) | Backup Service repositories (their plan's tasks) | ✓ ²⁴ | — ²⁴ | ✓ | ✓ | ✓ |
| CouchDB (2.1+) | Replication scheduler: `_replicator` documents and `_replicate` jobs | ✓ | ✓ ²⁵ | — ²⁵ | ✓ | ✓ |
| OrientDB | `OSchedule` events | — ²⁶ | — ²⁶ | — ²⁶ | — ²⁶ | ✓ |
| Apache IoTDB, TimechoDB | Continuous queries and pipes | — | — | ✓ ²⁷ | — | ✓ |
| TDengine | Streams | — ²⁸ | — ²⁸ | ✓ | — ²⁸ | ✓ |
| ksqlDB | Persistent queries | — ²⁹ | ✓ ²⁹ | ✓ ²⁹ | — ²⁹ | ✓ |
| Cloud Spanner | Backup schedules | — ³⁰ | — ³⁰ | — ³⁰ | ✓ ³⁰ | ✓ |
| Dremio | Reflections and their refreshes | ✓ ³¹ | ✓ ³¹ | — ³¹ | ✓ | ✓ |
| Power BI | Refreshes of the semantic models (and the DirectQuery cache's) | ✓ ³² | ✓ ³² | ✓ ³² | ✓ ³² | ✓ |

1. SQL Server Express has no SQL Server Agent, so its jobs never run on a schedule and cannot be started. They are still read, and enabling or disabling still edits `msdb`; the list says so. The same applies to every edition when the Agent is stopped: Run now and Stop are not offered and the next run is left empty.
2. A `DBMS_JOB` job (Oracle 12.1 to 18c) cannot be stopped (only ending the session that runs it does) and keeps no run history.
3. pg_cron has neither a run-now call nor a way to cancel a run, and it does not report the next run.
4. pg_cron keeps history only when `cron.log_run` is on; the list says when it is off.
5. pgAgent runs a job on demand only if it is enabled and an agent that may take it is connected.
6. TimescaleDB keeps only failures unless `timescaledb.enable_job_execution_logging` is on; the last run of `job_stats` is shown anyway.
7. Run now moves the schedule's next run to now and the scheduler starts it on its next pass (`jobs.scheduler.pace`, one minute by default).
8. openGauss keeps only the last run in the job's row: it is shown in the list, but there is no run list.
9. `DBMS_SCHEDULER.RUN_JOB` runs the job only in the calling session, so DBine does not offer Run now on these jobs.
10. MySQL-family events cannot be fired on demand, and the server keeps only `LAST_EXECUTED`, not a history.
11. Stopping an event needs `performance_schema`; it is off by default on MariaDB. With it off, a running event cannot be detected.
12. OceanBase's history rows have no start time or duration.
13. Doris cannot run an insert job on demand; only materialized-view jobs have Run now. Streaming, manual and instant insert jobs have no script.
14. StarRocks has no statement to run or cancel a plain task, and `information_schema.tasks` does not report whether a task is suspended, so plain tasks show as enabled. Refresh tasks of asynchronous materialized views can be run and stopped; enabling them is not offered because it would also take the view out of queries.
15. The Data Transfer Service has no call to cancel a run. The run's BigQuery job can be cancelled from the process list.
16. ClickHouse tags a refresh with its view only from 25.4. On 23.12 to 25.3 the views are listed without history and the tab says why.
17. Proton keeps only the last execution of each task. A profile with `readonly=1` cannot read it, so the list shows paused tasks without the last run.
18. InfluxDB 1.x has history only with `query-stats-enabled` in `[continuous_queries]`.
19. Elasticsearch keeps history for watches; transforms keep none.
20. Only for a one-off APOC job that is running. A repeating job can only be cancelled for good, so the tab shows the `apoc.periodic.cancel` call instead.
21. Explicit pending item (see below).
22. Only from a session connected to the `sysadmin` database; the list says so when it is read from another one.
23. `EXECUTE_TRIGGER` runs the procedure in DBine's session, so Run now returns when the procedure ends, not when the server accepts it. Only a superuser may call it.
24. The Backup Service has no call to cancel a running task, so there is no Stop. Run now takes an incremental backup of the repository; **Unir los backups de un rango de fechas** asks for the range first (see [Actions that ask for values](server-jobs.md#actions-that-ask-for-values)). Community Edition has no Backup Service, so its list is empty with a note. Eventing functions are not listed (they are triggers on document changes) and archived repositories have no scheduled tasks.
25. CouchDB has no pause, so there is no enable or disable. Stopping a `_replicator` replication deletes its document (the tab says so and the script recreates it); a transient `_replicate` job is cancelled.
26. OrientDB can't stop or pause an event by writing its status (only deleting the record removes it), has no call to run an event on demand, and keeps no run history. The tab says so.
27. Only for pipes (`START PIPE` / `STOP PIPE`). IoTDB 1.x and 2.x have only `CREATE`, `SHOW` and `DROP` for continuous queries, so those have no enable, run, stop or history. Credentials in pipe attributes are hidden in the detail, the step and the script.
28. Streams process data as it arrives: there is no run now, no run to stop and no history in the engine. Enabling and disabling uses `PAUSE STREAM` / `RESUME STREAM` (up to 3.3.6) or `STOP STREAM` / `START STREAM` (3.3.7+).
29. A persistent query always runs, so there is no Run now and no history (only the query's errors, shown in the detail). Enable and disable are `RESUME` / `PAUSE` (ksqlDB 0.26+). Stop is `TERMINATE`, which is permanent; the tab says so.
30. The API has no run-now, stop or pause for a backup schedule. History is the backups the schedule created; a failed scheduled backup leaves none, so failures don't show.
31. Run now is offered for physical datasets only (a view's reflection has none) and refreshes the dataset. Stop cancels the refresh in progress. Enable and disable are not offered: disabling a reflection drops its data and takes it out of queries, and the refresh policy belongs to the whole table or source.
32. The service runs one refresh at a time per model. **Run now** is a standard refresh on shared capacity (it counts against the 8 a day, scheduled ones included, and can't be cancelled) and an enhanced one on capacity. **Stop** only cancels an enhanced refresh (scheduled and portal refreshes can't be cancelled). **Enable / disable** edits the refresh schedule and only the model's owner may. **History** needs write permission on the model (the service returns 60 entries by default, DBine asks for up to 500). The API gives no next run. The DirectQuery cache's schedule has no history and no run now. Without a workspace on the connection and no model chosen, only the models the account can write to are listed (at most 25, with a note saying how many were left out). A read-only connection offers none of the three that change something. Built from documentation, not tested against a tenant. Detail in [`server-jobs.md`](server-jobs.md#power-bi-refreshes).

### System jobs

Some jobs come with the engine rather than from the user. DBine marks them and hides them by default; a per-connection toggle in the **Scheduled** group shows them. The engines that mark them, and by what:

- **Oracle:** jobs with `SYSTEM = 'TRUE'`, and jobs owned by Oracle-maintained schemas other than `SYSTEM`.
- **SQL Server:** `syspolicy_purge_history` and the jobs named `##MS_…`.
- **TimescaleDB:** jobs with `job_id` below 1000.
- **CockroachDB:** schedules owned by `node`.
- **Informix, GBase 8s:** the built-in tasks of the `sysadmin` scheduler.
- **SAP HANA:** jobs in the `_SYS` schemas.
- **Elasticsearch:** monitoring watches and managed transforms.
- **Qdrant:** every job is a collection's optimizer.
- **Milvus:** the jobs are `load:<collection>`, `compaction:<collection>`, `flush:<collection>`, `indexes:<collection>` and `import:<job id>`. Index builds run on their own as segments seal, so they have no run now.
- **Db2 for i:** Operational Assistant's backup entries (`QEZBKMG<day>`, `QEZBKTM<day>`) and entries added by an IBM-supplied profile that nobody signs on with (`QSYS`, `QSRVAGT`, `QMGTC`, `QYPSJSVR`, `QPM400`). A name that starts with Q is not enough: IBM i only recommends leaving those names to its own objects, so a user's `QUARTERLY` is a normal entry.

A job's own caveats, where the engine has any, show as notes in its tab.

### Engines with jobs only in part

These are limits of the engine, not missing work:

- **pg_cron (all its hosts):** one database holds the jobs (`cron.database_name`); from another database the list is empty and the note names it. Without superuser or `BYPASSRLS`, row-level security shows each user only their own jobs. `cron.alter_job` is the owner's, so enabling a plain user's job needs `EXECUTE` on it. Aurora DSQL has no extensions, so its list is always empty with a note.
- **Snowflake:** the last and next run need a running warehouse. The list never resumes a suspended warehouse; it says so and the history is refused. Without `ACCOUNTADMIN` or account-level `MONITOR EXECUTION`, the list falls back to the session's database and says it is partial.
- **Databricks:** the API gives no next run. The running state covers the 100 newest active runs and the last outcome the 200 newest finished ones; each cut adds a note. A user who is not a workspace admin gets a note that the list may be partial.
- **BigQuery:** scheduled queries are searched in the connection's location and the locations of the project's datasets; the note names them. The emulator has no Data Transfer Service, so its list is empty with a note.
- **Oracle:** without access to `DBA_SCHEDULER_JOBS` the list comes from the `ALL_` views and says it is partial. `CREATE ANY JOB` decides who may run or change jobs of other schemas; jobs owned by Oracle-maintained schemas (other than `SYSTEM`) are read only.
- **SQL Server:** a login with only `SQLAgentUserRole` sees its own jobs; one without an Agent role gets an empty list and a note naming the roles. A job sent by a master server (MSX) can be run and stopped on its target but not enabled or disabled; a multiserver job on its master can be run and stopped only by a sysadmin.
- **MySQL family:** with `event_scheduler` off the list still appears and the note says nothing runs. What a user can change depends on their grants (read from `SHOW GRANTS`), and the actions appear only where they are allowed.
- **Doris and StarRocks:** a user with only some databases sees only those jobs, and the list says so.
- **HANA, Db2 for i, Db2 LUW, SAP ASE, Informix, Virtuoso:** the list is shorter or empty, with a note, when the scheduler is not installed or the user cannot read its catalog (for example `DB2_ATS_ENABLE` off, no `*JOBCTL`, `sybmgmtdb` missing, `sysadmin` unreadable).
- **IRIS and Caché:** read only. Running, suspending and creating a task are `%SYS.Task` methods that SQL cannot reach. The data lives in `%SYS`; from another namespace the list is empty and the note asks to connect there.
- **LanceDB:** a job is one `OPTIMIZE` statement of one table, run when asked: `OPTIMIZE t` (everything), `COMPACT`, `PRUNE OLDER THAN 7 DAYS` or `INDEX`. A run is synchronous and can't be stopped. Only the prune has a schedule, Lance's auto cleanup: enabling it sets Lance's defaults (every 20 versions, those older than 14 days). The history of a job is the table's versions (a compaction is a `Rewrite`, an index update a `CreateIndex`); a prune commits nothing, so it has none.
- **Milvus:** the runs of compactions and index builds come from the management port: without it those jobs have no history. Imports are listed by the server.
- **Qdrant:** the server keeps the last finished optimizations in memory, so the history is lost when it restarts. Only the optimizers of the first collections are listed, and a note says how many.
- **Neo4j:** APOC's periodic jobs live in the server's memory, are lost on a restart and keep neither their statement nor their runs.
- **Vertica:** when the catalog is refused to a non-superuser the list is empty and says only a superuser sees the triggers. The server keeps only counters, not runs, and only a superuser may call `EXECUTE_TRIGGER`.
- **Dameng:** without the `SOI` role the list falls back to the user's own views, with a note.
- **Power BI:** the history, the schedule's owner and the editable fields depend on the account's rights on the model, and each note says which limit applies. Pro (shared capacity) allows 8 refreshes a day and only standard refreshes; a schedule has 8 time slots on shared capacity and 48 on capacity. A refresh that the service refuses because one is already running, or because the daily limit is reached, is reported and not retried.

### Engines without server jobs

These answer an empty list with a note (or `Unsupported`) and show no **Management** node.

| Engine | What is missing | Reason |
|---|---|---|
| Azure SQL Database | Jobs | It has no SQL Server Agent. Elastic Jobs live in a separate job database and are out of scope. |
| Azure Synapse (dedicated and serverless pools), Microsoft Fabric (warehouse, SQL database in Fabric) | Jobs | No SQL Server Agent. Scheduling is done in Fabric pipelines and notebooks or Synapse pipelines, outside TDS. |
| Babelfish for PostgreSQL | Jobs | It has an `msdb` but no Agent. The pg_cron of the underlying PostgreSQL belongs to the PostgreSQL driver, not to the T-SQL endpoint. |
| Amazon Redshift | Jobs | No jobs inside the database; scheduled queries live in Query Editor v2 and EventBridge. |
| Materialize, RisingWave | Jobs | No scheduled jobs: their materialized views are kept up to date incrementally. |
| CrateDB, Yellowbrick, H2, TiDB, Manticore, Firebird | Jobs | The engine has no job scheduler. TiDB was checked on v8.5.3: `CREATE EVENT` is a syntax error. |
| Denodo | Jobs | Work is scheduled in Denodo Scheduler, outside the database and not reachable through VQL. |
| SingleStore | Jobs | Pipelines are continuous loads from Kafka or S3, not scheduled jobs. Its scheduled jobs (the cloud Job Service) are managed through the portal and the Management API, not SQL. |
| GreptimeDB | Jobs | Its flows are continuous aggregations, not scheduled or on-demand jobs. |
| Trino, Presto, Athena, Impala, Spark Thrift Server, Kyuubi | Jobs | Query engines with no scheduler of their own; work is scheduled outside (Airflow, Oozie, EventBridge…). Hive 4 is the exception (see the table). |
| Teradata, Exasol, Netezza, CUBRID, SAP MaxDB | Jobs | No scheduler reachable through SQL: work is scheduled outside (Viewpoint, cron, CUBRID Manager) or in the DBM Server (MaxDB). |
| MonetDB, Ingres / Actian, Actian Zen, Mimer, OpenEdge, SQream, NuoDB, HeavyDB, Machbase, Apache Ignite, Ocient | Jobs | No job scheduler inside the database. |
| DuckDB, SQLite, libSQL, Access, dBase and other file databases | Jobs | There is no server process to run anything on a schedule. |
| NetSuite | Jobs | Read-only service that does not expose scheduled tasks. |
| Generic ODBC | Jobs | DBine doesn't know which engine is behind it. Use the engine's own preset or driver. |
| Redis, Valkey, Dragonfly | Jobs | No scheduler in the engine. |
| MongoDB, FerretDB | Jobs | No scheduler in the engine. Atlas triggers are configured in the Atlas service, outside the driver. |
| Cassandra, ScyllaDB | Jobs | No scheduler in the engine. |
| kdb+ | Jobs | Only the `.z.ts` timer exists: it is the state of the process, not a job with a definition. |
| Memgraph | Jobs | Triggers fire on data changes and periodic procedures run inside the caller's query. |
| Amazon Neptune | Jobs | No scheduled jobs inside the database. |
| Aurora DSQL | Jobs | No extensions, so no pg_cron. |
| Databend | Tasks | Explicit pending item (see below). |
| Azure Cosmos DB | Jobs | No server-side scheduler. Stored procedures, triggers and UDFs run only when called or on writes; scheduled work lives in Azure Functions (change feed), Data Factory or Logic Apps, outside the Cosmos DB API. |
| Apache Drill | Jobs | A query engine with no scheduler: it has no events, tasks or scheduled queries, and work is scheduled outside it (cron, Airflow). |
| Amazon DynamoDB | Jobs | No server-side scheduler. TTL deletion and point-in-time recovery are table settings, not jobs; scheduled work and backup plans live in EventBridge Scheduler, Lambda and AWS Backup, outside the DynamoDB API. |
| etcd | Jobs | No scheduler. Leases expire keys and auto-compaction is a server flag; neither is a job with a definition reachable through the KV or maintenance API. |
| Arrow Flight SQL (generic) | Jobs | The protocol defines no jobs API. Engines behind it have their own drivers (Dremio's reflection refreshes, Apache Doris jobs); use those. |
| Apache Phoenix | Jobs | No scheduler. Async index builds and statistics run through external tools (IndexTool MapReduce, HBase), not a job catalog reachable through the Avatica query server. |
| Apache Solr | Jobs | No scheduler since the DataImportHandler was removed in Solr 9. Solr 8's autoscaling scheduled triggers were removed in 9.0 and are not covered. |
| Qdrant | A scheduler; stopping an optimization; run history after a restart | Qdrant schedules nothing: it optimizes by itself when its segments need it, so there is no schedule to create or edit. The API has no call to stop a running optimization or to clear the history. |
| Chroma | Jobs and a scheduler | It has no jobs and schedules nothing: its API has no scheduled tasks or background work to list. |
| Pinecone | A scheduler to administer; running a schedule on demand; stopping a restore job or a backup schedule | Pinecone has no scheduler to design: its backup schedules, imports, restore jobs and conversions are jobs the server runs and DBine lists. A schedule can only be enabled or disabled, and a backup now is made from the Backups tab; a restore job runs to its end. |
| LanceDB | A scheduler for compaction, optimization and index updates; stopping a run; the history of a prune | Lance has no scheduler: those run when asked, and only the cleanup of old versions has Lance's own auto cleanup. Its optimize call runs to the end before it returns, and a prune removes files without committing a version, so there is nothing to read back. |
| Faiss | Everything | It has no scheduled tasks, jobs or scheduler: each command runs when it is asked. |
| Milvus | A scheduler; stopping a job; run history without the management port | Milvus schedules nothing: compactions, flushes and index builds run on their own, and they show as the server's jobs. Its API has no call to stop a load, a compaction, a build or an import. The runs of compactions and index builds are on the management port, which Zilliz Cloud doesn't expose. |
| Ahnlich, Ahnlich AI | Jobs and a scheduler | Ahnlich has no scheduled tasks or background jobs that its protocol shows. |
| HelixDB | Server jobs and a scheduler | HelixDB has no jobs or scheduler: each index build runs on its own and is followed with `get_index_operation`. |
| Weaviate | Server jobs and a scheduler | Weaviate has no jobs: it schedules nothing. Asynchronous indexing and the cleanup of deletions run on their own and show in the Monitor; backups are in Backups. |

### Explicit pending items

These are not engine limits:

- **SAP ASE, Script:** the columns of `sp_sjobhelp`'s list are not documented, so the schedule cannot be rebuilt reliably. The list mapping is also unverified against a server.
- **Databend, tasks:** `CREATE TASK … SCHEDULE` and `task_history` exist only in Databend Cloud (self-hosted servers refuse them). Pending until there is a Databend Cloud account to test against.
- **EDB `DBMS_SCHEDULER`, Run now:** `RUN_JOB` runs in the calling session. Queuing it through a one-shot `DBMS_JOB` is the plan, but it depends on two behaviours that were not confirmed on a real server.
- **Doris, Stop:** it works by `CANCEL TASK`, but a positive stop was not observed because the refresh ends before the stop arrives.
- **Oracle `DBMS_JOB` (12.1 to 18c) and SQL Server master/target (MSX/TSX) setups:** implemented, covered by unit tests only.

### Tested against real servers

Live tests (containers `dbine-test-*`):

- SQL Server 2022 with the Agent running and stopped, and with the `sysadmin` and reader roles; SQL Server answering as Babelfish (no jobs); the `babelfish` driver.
- Oracle 26ai Free (23.26.3): `DBMS_SCHEDULER` jobs, privileges and run, with the scheduler turned off.
- PostgreSQL 16 with pg_cron 1.6 (including a plain user and another user's job with the same name); pg_cron and pgAgent with its daemon; TimescaleDB; YugabyteDB with pg_cron; CockroachDB; Apache Cloudberry; openGauss; and PostgreSQL without any scheduler.
- MySQL 8.4.11, MariaDB 11.8.9, OceanBase CE 4.4.2.1 (events), Apache Doris 4.1.3, StarRocks 4.1.4.
- ClickHouse (22.8, 24.8 and 26.9), Timeplus Proton 3.0.31 (read-write and read-only), InfluxDB 1.8 (with query statistics), 2 and 3, Elasticsearch 8.15.3 (transforms, and watches with a trial license), OpenSearch 2.17.1, Open Distro 1.13.3, Neo4j 5.26 with and without APOC, Memgraph (none).
- BigQuery emulator: only that it lists nothing and says why; there is no Data Transfer Service in it.
- TiDB 8.5.3 was checked to confirm it has no events.
- Couchbase Enterprise 8.0.0 (`dbine-test-couchbase-ee`): the full flow, and two limited users that get a note instead of an error; Community 8.0.2: no Backup Service, empty list with a note.
- CouchDB 3.5.2, including a non-admin user and the document ids `.` and `..`.
- OrientDB 3.2.
- Apache IoTDB 1.3.2 and 2.0.5 (continuous queries and pipes).
- TDengine 3.3.6.13 (`dbine-test-tdengine`) and 3.4.3.9 (`dbine-test-tdengine34`).
- ksqlDB (`cp-ksqldb-server` 7.7.1).
- Dremio 26.0.5: stopping the first full refresh of a 10M-row table, then Run now.
- Qdrant 1.20.2: each collection's optimizer as a job: its runs, run now, enable and disable, and the script.
- Pinecone Local: the jobs answer as a server without backup schedules, imports or restore jobs does; their requests are checked against Pinecone's 2026-04 OpenAPI spec and the in-crate stand-in. Never the real service.
- Milvus 2.6.27: load and release, compaction and flush as jobs of a collection, with the script.

Built from the vendor's documentation, not run against a real server through DBine: Cloud Spanner (only its emulator was available: it answers `UNIMPLEMENTED`, so the empty list with a note was tested live; list, detail, history, script and the permission notes are covered by fixture tests), Snowflake, Databricks and BigQuery's Data Transfer Service (the live tests skip without credentials), Azure SQL Managed Instance and SQL Server 2008 R2 / 2012 (the same code as SQL Server 2022), Autonomous Database (the same code as Oracle), Aurora, RDS, Cloud SQL, AlloyDB, Azure, Supabase and Neon variants of pg_cron and MySQL, VeloDB, EDB Postgres Advanced Server, KingbaseES, SAP HANA, Db2 (LUW, z/OS, i), Informix and GBase 8s, SAP ASE, SAP SQL Anywhere, InterSystems IRIS and Caché, Hive 4 and Cloudera, Dameng and Altibase. Vertica 25.4 and Virtuoso 7.2.14 had their catalogs and time-zone behaviour checked with the vendor's own client (`vsql`, `isql`), not through DBine's ODBC path. The ODBC-based engines have fixture and unit tests, and live tests in `crates/drivers/odbc/tests/jobs.rs` that need their ODBC driver.

### Managing the scheduler

Beyond listing jobs, an engine can let DBine manage its scheduler whole: every kind of object it has, created, edited and deleted from a designer the driver describes, with the script shown before it runs ([`server-jobs.md`](server-jobs.md#managing-the-scheduler)). The contract is the `scheduler` capability plus the session methods `scheduler_info`, `scheduler_items`, `scheduler_form`, `scheduler_script`, `scheduler_save`, `scheduler_delete_script`, `scheduler_delete`, `scheduler_action_script`, `scheduler_action`, `run_job_from`, `clear_job_history` and `scheduler_logs` (`crates/dbine-driver/src/scheduler.rs`). Each kind says whether it can be created, edited and deleted, which actions it has, and whether its jobs can start at a step or clear their history; an item can narrow that (a system object, an object the login may not change). A read-only connection shows the forms and their scripts but saves, deletes, runs actions, starts and clears nothing.

In the table, **Actions** are the ones a kind has besides create, edit and delete and besides the jobs list's Run now, Stop and Enable / Disable; each is shown as a script and confirmed first. ✓ = offered, — = the engine has no way to do it (the engine's note says why). Each note has the engine's way of saving, what it recreates (the script marks it with a warning the user must accept), and the reason for every gap. Where the [Server jobs](#server-jobs) table lists an engine and this one does not, it has no designer, and the Server jobs notes say why.

| Engine | Kinds | Create, edit, delete | Actions | Start at a step | Clear history | Scheduler log |
|---|---|---|---|---|---|---|
| SQL Server, SQL Server 2008 R2 / 2012 ¹ | Jobs, shared schedules, operators, alerts, proxies, categories | ✓ | Alerts: reset the count, enable, disable | ✓ | ✓ | ✓ |
| Azure SQL Managed Instance ² | Jobs, schedules, operators, categories | ✓ | — | ✓ | ✓ | ✓ |
| SQL Server Express ³ | The same, read only | — | — | — | — | — |
| Azure SQL Database, Azure Synapse, SQL database in Fabric, Fabric warehouse, Babelfish ⁴ | None | — | — | — | — | — |
| Oracle (12c+; 11.2 where its views allow) ⁵ | Jobs (`DBMS_SCHEDULER`; `DBMS_JOB` before 19c), programs, schedules, chains, file watchers, credentials, job classes, windows, window groups, database and external destinations, destination groups, resources, incompatibilities, the Scheduler's attributes | ✓ | Windows: open, close. Programs and chains: run now. Jobs: force stop, end a detached run; a running chain: change a step, stop a step | ✓ (chains) | ✓ | ✓ |
| Oracle Autonomous Database ⁶ | The same, without file watchers or remote destinations | ✓ | The same; no force stop on Oracle's own jobs | ✓ (chains) | ✓ | ✓ |
| PostgreSQL with pg_cron (also Aurora, RDS, Cloud SQL, AlloyDB, Azure, Supabase, Neon, Fujitsu Enterprise Postgres), YugabyteDB, Greenplum and Greengage with pg_cron ⁷ | Jobs | ✓ | — | — | ✓ | — |
| PostgreSQL with pgAgent ⁸ | Jobs (steps, schedules, exceptions), job classes | ✓ | Jobs: schedule for now | — | ✓ | — |
| TimescaleDB ⁹ | Jobs; compression, retention, continuous aggregate refresh, reorder and compaction policies | ✓ | Jobs and policies: run now | — | ✓ (2.10+) | — |
| Apache Cloudberry ¹⁰ | Tasks | ✓ | — | — | — | — |
| CockroachDB ¹¹ | Backup schedules, changefeed schedules, changefeeds, the cluster's own schedules, row-level TTL | ✓ | Schedules and a table's TTL: schedule for now | — | — | — |
| openGauss ¹² | `DBMS_JOB` jobs | ✓ | Jobs: schedule for now | — | — | — |
| EDB Postgres Advanced Server ¹³ | `DBMS_JOB` jobs; `DBMS_SCHEDULER` jobs, programs, schedules | ✓ | Jobs: run now | — | ✓ | — |
| KingbaseES ¹⁴ | `DBMS_JOB` jobs; `DBMS_SCHEDULER` jobs, programs, schedules | ✓ | Jobs: run now | — | — | — |
| MySQL, Percona, MariaDB, Aurora MySQL, Cloud SQL for MySQL, Azure Database for MySQL ¹⁵ | Events | ✓ | — | — | — | ✓ (MySQL 8.0.22+) |
| OceanBase (MySQL mode) ¹⁶ | Events | ✓ | — | — | — | — |
| Apache Doris, VeloDB (2.1+) ¹⁷ | Jobs (once, recurring, streaming), materialized views' refresh | ✓ | Views: refresh what changed, refresh all | — | — | — |
| StarRocks ¹⁸ | Tasks, materialized views' refresh | ✓ | Tasks: suspend, resume. Views: refresh what changed, refresh all | — | — | — |
| Db2 LUW ¹⁹ | Administrative Task Scheduler tasks | ✓ | — | — | ✓ | ✓ |
| Db2 for z/OS ²⁰ | Administrative scheduler tasks (stored procedure or JCL) | ✓ | — | — | — | ✓ |
| Db2 for i ²¹ | Job schedule entries | ✓ | — | — | — | — |
| Informix, GBase 8s ²² | DB Scheduler tasks, sensors, groups | ✓ | — | — | ✓ | ✓ |
| Hive 4, Cloudera Hive ²³ | Scheduled queries | ✓ | — | — | — | — |
| Vertica 11.1.1+ ²⁴ | Scheduled triggers, schedules | ✓ | — | — | — | — |
| SAP ASE ²⁵ | Scheduled jobs, jobs, schedules | ✓ | — | — | ✓ | — |
| SAP SQL Anywhere ²⁶ | Events | ✓ | — | — | — | — |
| InterSystems IRIS, Caché ²⁷ | Task Manager tasks, read only | — | — | — | — | — |
| Dameng ²⁸ | Job-system jobs, `DBMS_JOB` and `DBMS_SCHEDULER` jobs, operators, alerts | ✓ | — | — | ✓ | — |
| Altibase ²⁹ | Jobs | ✓ | — | — | — | — |
| OpenLink Virtuoso ³⁰ | Scheduled events | ✓ | — | — | — | — |
| Snowflake ³¹ | Tasks (graphs and standalone), alerts, task graph objects | ✓ | Alerts and task graph objects: run now. Tasks and task graph objects: run with another configuration | ✓ (from the root of a graph) | — | ✓ |
| Databricks, Azure Databricks ³² | Jobs | ✓ | Run with parameters (job or task parameters, tasks, pipeline full refresh) | ✓ | ✓ | — |
| BigQuery ³³ | Scheduled queries (Data Transfer Service) | ✓ | Run for past dates (backfill) | — | ✓ | — |
| Cloud Spanner ³⁴ | Backup schedules | ✓ | — | — | — | — |
| ClickHouse (23.12+) ³⁵ | Refreshable materialized views | ✓ | — | — | ✓ (25.4+) | ✓ |
| Timeplus Proton (3.0+) ³⁶ | Tasks | ✓ | — | — | — | — |
| InfluxDB 2.x and Cloud ³⁷ | Tasks | ✓ | — | — | ✓ | — |
| InfluxDB 1.x ³⁸ | Continuous queries | ✓ | — | — | ✓ (with query stats) | — |
| InfluxDB 3 Core and Enterprise ³⁹ | Processing-engine triggers | ✓ | — | — | — | ✓ |
| Apache IoTDB, TimechoDB ⁴⁰ | Continuous queries, pipes, pipe plugins | ✓ | — | — | — | — |
| TDengine ⁴¹ | Streams | ✓ | Streams (3.3.7+): recalculate a time range | — | — | — |
| ksqlDB, Confluent Platform ⁴² | Persistent queries | ✓ | — | — | — | ✓ |
| Dremio ⁴³ | Reflections, table refresh policies, source refresh policies | ✓ | Table policies: refresh its reflections now | — | — | ✓ |
| Arrow Flight SQL (generic, including a Dremio reached through it) ⁴⁴ | None | — | — | — | — | — |
| Elasticsearch ⁴⁵ | Jobs (transforms, watches, snapshot lifecycle policies), ILM policies | ✓ | Transforms: reset, start from a time (8.7+). Watches: acknowledge all or the chosen actions | ✓ (watches) | ✓ | ✓ |
| OpenSearch, Open Distro ⁴⁶ | Jobs (transforms, alerting monitors, snapshot management policies), ISM policies | ✓ | Monitors: acknowledge the chosen alerts | — | — | ✓ |
| Couchbase Enterprise (7.0+) ⁴⁷ | Backup repositories (active, archived, imported), plans, Backup Service settings | ✓ | Repositories: full backup now, merge all backups now, merge the backups between two dates | ✓ (one task of the plan) | — | ✓ (7.1+) |
| CouchDB ⁴⁸ | Replications (`_replicator` and transient), each node's replicator settings | ✓ | — | — | — | — |
| OrientDB ⁴⁹ | Scheduled events (`OSchedule`) | ✓ | — | — | — | — |
| Neo4j (APOC) ⁵⁰ | APOC background jobs | ✓ | — | — | — | — |
| SAP HANA ⁵¹ | Scheduler jobs | ✓ | — | — | — | — |
| Power BI ⁵² | Refresh schedules, DirectQuery cache schedules | Edit only | Refresh schedules: refresh now, cancel the refresh in progress | — | — | — |

1. Each save is one T-SQL script of msdb's documented procedures in one transaction, a diff against what msdb has: a job is changed in place (id and history stay), its steps inserted, updated, deleted and renumbered by msdb. `sp_delete_jobstep` turns a reference to the step after the deleted one into "quit"; the same script sets it back. Revoking a role or Windows principal from a proxy, and granting a Windows login, run after the commit: msdb checks them by impersonating the principal inside a TRY/CATCH, which dooms an open transaction. `sp_update_proxy` cannot empty a proxy's description. A job's new schedule belongs to the job's owner (`sp_add_jobschedule`); removing a schedule from a job deletes it when no other job uses it and the login may (sysadmin or the schedule's owner), otherwise it is only detached. Who may do what follows msdb: sysadmin changes anything; SQLAgent role members create jobs and schedules and change their own; operators, alerts, proxies and categories are sysadmin's. The tree offers no edit or delete where msdb refuses it: a job a master server sent (14274), another owner's job or shared schedule for a login without sysadmin (14525, 14394), or a system category (id under 100, 14276). **Alerts** (sysadmin) have three actions: reset the count (`sp_update_alert` with `@occurrence_count = 0` and the server's date and time), enable and disable. A performance condition picks its object, then a counter of it, then an instance of that counter, from `sys.dm_os_performance_counters` (typed if the login lacks `VIEW SERVER STATE`); a new or changed condition is checked as `sp_verify_performance_condition` does, matching the object past its instance prefix and saving it with this server's. msdb checks the stored condition on every `sp_update_alert`, so an alert whose counter instance is gone cannot be saved, reset, enabled or disabled until its condition changes. **Start at a step** needs the Agent running and `EXECUTE` on `sp_start_job` (SQLAgent roles). **Clear history** needs `EXECUTE` on `sp_purge_jobhistory` (`SQLAgentOperatorRole` or sysadmin), even for a job the login owns; where the login can't, the tab doesn't offer it. **Log:** the Agent's error log and its archives (`sp_readerrorlog … 2`): `securityadmin`, or `VIEW SERVER STATE` / `VIEW ANY ERROR LOG` from SQL Server 2022. Recycling the log is not offered: logs are not a kind, so the contract has nowhere to put an action on them.
2. Managed Instance has no alerts, proxies or idle-CPU schedules; the step types are the ones its Agent lists.
3. Express has `msdb` but no Agent.
4. No SQL Server Agent (Azure SQL Database, Synapse, Fabric SQL database: no kinds, with a note) or no scheduler at all (Fabric warehouse, Babelfish). See [Engines without server jobs](#engines-without-server-jobs).
5. Each save is one PL/SQL block of documented `DBMS_SCHEDULER`, `DBMS_CREDENTIAL` and `DBMS_JOB` calls. A create is undone (the object dropped) if a later call fails. An edit is a diff in place (`SET_ATTRIBUTE`, `DEFINE_*`, `ALTER_CHAIN`, member calls); Oracle commits each `DBMS_SCHEDULER` and `DBMS_CREDENTIAL` call, so an edit that fails keeps the calls before it, and the script says so. An enabled job or program is disabled before its action or schedule changes and enabled at the end; if a call in between fails it stays disabled and the error says so (enabled, it would run half changed). A calendaring repeat interval is checked with `EVALUATE_CALENDAR_STRING` first. A chain step redefined as another type loses its credential and destination. Oracle cannot rename Scheduler objects; a credential's password is bound and masked in the script. Windows, window groups, job classes and the attributes need `MANAGE SCHEDULER`; objects in a schema are changed by their owner, with `ALTER` on them, or with `CREATE ANY JOB` (`CREATE ANY CREDENTIAL` for credentials). Oracle's own objects (in `SYS` or a schema Oracle maintains, `SYSTEM` aside, flagged as system, job classes and `ORA$…` window groups) open read only and are not deleted; the maintenance windows and `MAINTENANCE_WINDOW_GROUP` can be changed, not deleted. Remote destinations created by the Scheduler agent (`schagent -registerdatabase`) are listed, shown and dropped (`DROP_AGENT_DESTINATION`), not created or changed. Fields and tabs show only for the modes and types they apply to. Not offered: job attributes the dictionary doesn't show (`parallel_instances`, `database_role`, `follow_default_timezone`); fixed after creation are a job's style, whether a schedule is time- or event-based, and the constraint level of resources and incompatibilities. E-mail notifications need the `email_server` attribute. **Actions**, each shown as a block first: *open* (`OPEN_WINDOW`; only one window is open at a time, so the open one is closed with `force => TRUE`; not on a disabled window) and *close* (`CLOSE_WINDOW`) a window, with `MANAGE SCHEDULER`; *run now* a program or chain in a run-once job in the login's schema that Oracle drops when it ends (`RUN_PROG$…`, `RUN_CHAIN$…`), needing `CREATE JOB` plus `EXECUTE` on another user's object, and for a program only when it needs no credential and every argument has a value; *force stop* (`STOP_JOB` with `force => TRUE`) any running job the login can see, with `MANAGE SCHEDULER`; *end a detached run* (`END_DETACHED_JOB_RUN`) where the login manages the job. Oracle's own programs and chains run from their own jobs and are not offered. A `DBMS_JOB` job before 19c stops only by ending its session and keeps no history. **Start at a step** is for a chain job: `RUN_CHAIN` in a run-once job of its own, which needs two free job slaves; any other job's only step is itself. **Clear history** is `PURGE_LOG`, which Oracle requires `MANAGE SCHEDULER` for even from the owner. **Log:** `*_SCHEDULER_JOB_LOG`, `*_SCHEDULER_JOB_RUN_DETAILS`, `*_SCHEDULER_WINDOW_LOG` and `*_SCHEDULER_WINDOW_DETAILS`, newest 500 rows each. Without access to the `DBA_` views the `ALL_` views are read and the list says it is partial. **Running chains** (a job running a chain now, where the login manages it: owner, `ALTER` on it or `CREATE ANY JOB`; both actions ask for a step first, listed from `*_SCHEDULER_RUNNING_CHAINS` with its state and flags; steps of a nested chain are not listed): *change a step* (`ALTER_RUNNING_CHAIN`: state to `SUCCEEDED`, `FAILED` with an error number or `NOT_STARTED`; `SKIP` on or off for a step not started; `PAUSE`; `PAUSE_BEFORE`, 12.1+, for a step not started; or its pause taken off) and *stop a step* that is running (`STOP_JOB` of `"OWNER"."JOB"."STEP"`, by force with `MANAGE SCHEDULER`). Oracle does not change the state of a running step (refused before the call). After a state change, a stop or a pause taken off it evaluates the chain's rules again, so other steps may start, or the chain may end and stop the steps still running; the script warns. Tested against Oracle 23 Free.
6. Built from documentation, not tested against a server; the same code as Oracle. No executable, external-script, SQL*Plus or RMAN jobs or programs.
7. `cron.schedule_in_database` (1.4+), `cron.alter_job` with only what changed, `cron.unschedule`. pg_cron grants `schedule_in_database` and `alter_job` to its owner only: other users' new jobs run in this database, as them, active, and of existing ones only the schedule and command change (the other fields read only, with a note). Without `alter_job`, `cron.schedule` with the job's name changes it in place. A rename is an `UPDATE cron.job` where allowed; otherwise the job is scheduled again (new id, history left under the old one) and the script says so. Another user's job is read only unless the login is a superuser. No Run now and no Stop in the designer: pg_cron has no call that runs a job outside its schedule. Clear history is `DELETE FROM cron.job_run_details`, offered only when the login may delete from it. No scheduler log of its own: the runs are in `cron.job_run_details`. A pg_cron job is one command, so there is no step to start at. Of the engines in the row, Greenplum and Greengage with pg_cron and the managed services are built from documentation (see below).
8. A job is created in one `DO` block (job, steps, schedules, exceptions) and changed in another with only what differs, rows matched by id; a form older than the job is refused. A remote step's connection string comes without its password or its client key's passphrase: the password is a secret field (kept, replaced or removed) and both are masked in the script. "Schedule for now" is pgAdmin's Run now (`UPDATE pgagent.pga_job SET jobnextrun = now()`): an agent starts the job on its next poll and DBine doesn't wait. Offered for an enabled job that is not running, with `UPDATE` on `pga_job`. A job class in use is not deleted. Clear history is `DELETE FROM pgagent.pga_joblog` except the run in progress. Without `INSERT`, `UPDATE` and `DELETE` on pgAgent's tables the jobs are read only. pgAgent always runs all of a job's enabled steps in the order of their names, so it cannot start at a step; it keeps its history in `pga_joblog`, with no separate scheduler log.
9. `add_job` / `alter_job` / `delete_job` and `add_*_policy` / `remove_*_policy`. A job's procedure or a policy's hypertable can't change: it is deleted and added again (new id, no statistics or history), and the script warns. `alter_job` always gets the job's time zone (it drops it otherwise). Fixed schedules, time zones, a new initial start (2.9+) and check functions (2.7+) are shown and written only where the installed version takes them. Run now is `CALL run_job(id)` in DBine's session, which waits for it to end; for the job's owner or a superuser, not while it runs. The extension's own jobs (ids below 1000) are rescheduled and reconfigured, never deleted; only a job's owner or a superuser changes one. Clear history deletes from `bgw_job_stat_history` (2.15+) or `job_errors` (2.10–2.14), with `DELETE` on it. A job is one procedure: no steps; no scheduler log (the history is the job's).
10. `CREATE TASK` / `ALTER TASK` / `DROP TASK`; another user's task is changed as that user (`SET LOCAL ROLE`, a superuser's right), and is read only for anyone else. A rename, or another user's task given to another user, drops and creates the task again (new id, history lost: `DROP TASK` deletes it). A task runs only on its schedule and has no run call; its history, `pg_task_run_history`, is a system catalog that cannot be cleared.
11. Backups: `CREATE SCHEDULE … FOR BACKUP` (a full plus incremental pair is one schedule), changed in place with `ALTER BACKUP SCHEDULE`; changing what is backed up or the incrementals' location drops and creates it in one transaction (new ids, no run history; the backups stay). Changefeed schedules have no `ALTER`: any change but "Active" drops and creates them. Changefeeds change only while paused: DBine pauses a running one, waits up to 60 s, changes it and resumes it; if the change fails it resumes it and says so. A changefeed's query can't change; deleting one is `CANCEL JOB`. Row-level TTL: `ALTER TABLE … SET / RESET (ttl_*)`, each schema change committed on its own. "Schedule for now" moves an active schedule's next run to now and the cluster's scheduler starts it on its next pass (`jobs.scheduler.pace`): `ALTER BACKUP SCHEDULE … EXECUTE [FULL] IMMEDIATELY` (24.1+) for backups, `EXECUTE SCHEDULE` (26.1+) for every other schedule and a table's TTL. CockroachDB takes it from the schedule's owner (for a TTL, whoever created the table) or `REPAIRCLUSTER`; DBine offers it to the owner or an admin. The cluster's own schedules: their recurrence is a cluster setting (an admin's), they pause and resume, never deleted. What the tree offers follows the login: a backup schedule needs `BACKUP`, a changefeed `CHANGEFEED`; another user's schedule is read only. Credentials (locations, sinks, `webhook_auth_header`, the encryption passphrase) are masked in the script and in errors. Runs are cluster jobs, which cannot be deleted, so there is nothing to clear; a schedule or changefeed is one statement, so no steps; no scheduler log.
12. `pkg_service.job_submit` / `job_update` / `job_finish` / `job_cancel` in `BEGIN … COMMIT`; dates in the server's local time. `pkg_service` has no call that runs a job: "Schedule for now" moves its next run to a moment already past, which the scheduler takes within a second (DBine doesn't wait). Offered for an enabled, idle job of the login (its `log_user`; `priv_user` does not count) or of anyone for a system administrator, and only while `job_queue_processes` is above 0. openGauss keeps only a job's last run in its row, so there is no history to clear.
13. `DBMS_JOB`: `SUBMIT` / `WHAT` / `NEXT_DATE` / `INTERVAL` / `BROKEN` / `REMOVE` in one block; before EPAS 16 the package keeps its jobs in pgAgent and they change as pgAgent jobs. `DBMS_SCHEDULER`: `CREATE_JOB` (its own action, repeating by fields or a calendaring expression, or once; or a program and a schedule), `CREATE_PROGRAM` with `DEFINE_PROGRAM_ARGUMENT`, `CREATE_SCHEDULE`, `SET_JOB_ARGUMENT_VALUE`, `ENABLE` / `DISABLE`, `DROP_*`. EDB has no `SET_ATTRIBUTE`: enabling and argument values change in place; anything else drops and creates the object again in the same block (a job loses its run history; a program or schedule only while no job uses it). Only a stored procedure takes arguments. Run now is `DBMS_JOB.RUN` or `DBMS_SCHEDULER.RUN_JOB(name, TRUE)`, in DBine's session, which waits for it to end; not while the job runs (the jobs list doesn't offer it for `DBMS_SCHEDULER` because `RUN_JOB` runs in the calling session). EDB resolves names in the caller's schema: a user changes and runs only their own objects, a superuser any `DBMS_JOB` job. Clear history needs the login to read `sys.jobs` and `sys.job_run_details` and delete from the latter. Jobs here are one command, so no steps. Built from documentation, not tested against a server.
14. `DBMS_JOB` with `CALL` in `BEGIN … COMMIT`, jobs known by their `kdb_job` name. `DBMS_SCHEDULER` (`kdb_schedule`): `CREATE_JOB` (a program and a schedule), `CREATE_PROGRAM`, `CREATE_SCHEDULE`, `ENABLE` / `DISABLE`, `DROP_*`; any other change drops and creates the object again. Run now is `CALL DBMS_JOB.RUN(n)` or `CALL DBMS_SCHEDULER.RUN_JOB(name)`, outside a transaction, for the user's own jobs or a superuser, not while the job runs. A program's connection string is neither read nor written. The history is in views whose table is not documented, so it is not cleared. Built from documentation, not tested against a server.
15. Events are created with `CREATE DEFINER = … EVENT` under the SQL mode and time zone the form names (the session's are put back after). An edit is one `ALTER DEFINER = … EVENT` with only what changed, plus `RENAME TO` for a new name or database; where `ALTER EVENT` keeps an `ENDS` that was left out (MariaDB, MySQL 5.7), removing the end takes a first `ALTER`, and the old schedule is put back if the second fails. The body is one statement or one `BEGIN … END` block. On MySQL 8.0.16+ a login without `SYSTEM_USER` cannot change, take over or drop an event whose definer holds it: those events open read only, and those accounts are not offered as definer (if `mysql.global_grants` cannot be read, root's and the `mysql.*` accounts are assumed to hold it, never the login's own). Another plain account's event is taken over by naming the login as definer. With autocommit off, a change is refused while a transaction is open. No actions: the server runs an event only on its schedule and has no statement that runs it now. An event has no steps. MySQL and MariaDB keep only `LAST_EXECUTED`, so there is no history to clear. The log is the scheduler's lines in `performance_schema.error_log` (MySQL 8.0.22+, `SELECT` on it); MariaDB does not expose its error log through SQL.
16. As for MySQL, except that OceanBase creates and changes events only in the current database (the script starts with `USE`), does not move one to another database, and reads every time in the tenant's global zone. Its run log has no purge statement in MySQL mode and no SQL access to the error log. Tested only with unit tests: `dbine-test-oceanbase` needs 6 GB to boot.
17. Doris has no `ALTER` for a scheduled job, so any change other than enabled drops it and creates it again; its task history, counters and creation time are lost (the script warns), and a failed create puts the old job back. A one-time job whose time has passed, or that already ran, is read only except enabled, because Doris does not create one in the past. Streaming jobs (`ON STREAMING`) change in place: paused, `ALTER JOB`, resumed. Only streaming jobs take properties: Doris accepts `PROPERTIES` on a scheduled job but neither keeps nor applies it, so the form shows them only for streaming jobs and refuses them elsewhere. A job's statement is one `INSERT … SELECT`; Doris does not report which database a job was created in, so the form asks for it when the statement names tables without one. Jobs that copy another database's changes (`FROM … TO DATABASE`) are created with SQL; DBine changes their properties and state and deletes them, but refuses any change that would recreate them, because they would read their source again from the start. A view's refresh (method, trigger, properties, paused) changes in place with `ALTER MATERIALIZED VIEW`; it is created and dropped with its view, so its row cannot be deleted here. The view actions run while its refresh job is running or paused (`REFRESH MATERIALIZED VIEW … AUTO` / `COMPLETE`). Jobs have no actions: Doris has no statement that runs one now (grammar checked up to 4.1.3). Jobs have no steps, no statement deletes a job's tasks, and Doris and StarRocks have no scheduler log.
18. A task's properties change in place (`ALTER TASK … SET`); a change of schedule, statement, database or name drops the task and submits it again, losing its run history. A task without a schedule runs again when resubmitted, so if its resubmit fails it stays dropped. Tasks have suspend and resume (`ALTER TASK … SUSPEND | RESUME`); there is no run now or stop, because StarRocks has no statement for them (checked up to 4.1.4). A pipe's tasks (`pipe-…-task-…`) belong to the server: read only, no actions, not deleted. A view's refresh (manual, on base-table change, or scheduled), its properties and whether it is active change in place; it is created and dropped with its view. On an active view, refresh what changed (`REFRESH MATERIALIZED VIEW … WITH ASYNC MODE`) or all of it (`… FORCE WITH ASYNC MODE`). Tasks have no steps; StarRocks expires task runs on its own, so there is nothing to clear.
19. `SYSPROC.ADMIN_TASK_ADD` / `ADMIN_TASK_UPDATE` / `ADMIN_TASK_REMOVE`. Schedule, end, maximum runs and remarks change in place; a new name, procedure or input query removes and adds the task again in one transaction (status records and run count start over). Db2 refuses a begin or end in the past, so a kept past begin goes as NULL. Each user sees and changes the tasks they created. Clear history is `ADMIN_TASK_REMOVE` with an end time, which deletes the status records up to it and keeps the task. A task calls one procedure, so no steps. Log: `SYSTOOLS.ADMIN_TASK_STATUS`. Built from documentation, not tested against a server.
20. Return code and message come back as output parameters (12: refused, with the scheduler's message). The task name of `ADMIN_TASK_ADD` is an input-output parameter, bound; the name Db2 returns is the task's id. The password is a bound parameter, never in the statement text (which Db2 keeps in its dynamic statement cache), masked in the script and never read back; with a user, Db2 needs it on every save, so it is typed again (up to 24 characters). Name and work cannot change in place: a new name adds the new task first and removes the old (a refused add leaves the old task as it was; a failed removal says both now exist). Only the task's creator or a user with `SYSOPR`, `SYSADM` or `SYSCTRL` may update, remove or cancel it; that authority cannot be read reliably from SQL (installation parameters, secondary IDs, an external security product), so the form of another user's task says so but stays editable and the server decides. Stop is `ADMIN_TASK_CANCEL`, from the designer and the jobs list. No call clears a task's status; the log is `DSNADM.ADMIN_TASK_STATUS()`. Built from documentation, not tested against a server.
21. `ADDJOBSCDE` / `CHGJOBSCDE` / `RMVJOBSCDE` / `HLDJOBSCDE` / `RLSJOBSCDE` through `QSYS2.QCMDEXC`, one command after another (no commitment control). A rename adds the entry under the new name and then removes the old (new entry number, last submission dates lost). Dates go as `YYMMDD` after `CHGJOB DATFMT(*YMD)` (1940–2039). Others' entries need `*JOBCTL`. IBM's own entries (see [System jobs](#system-jobs)) are read only; a user's `Q`-named entry is a normal one, and the script notes IBM's recommendation about such names. No Run now: option 10 of `WRKJOBSCDE` has no command. The scheduler keeps no history of its entries (the QHST log has it). Built from documentation, not tested against a server.
22. INSERT / UPDATE / DELETE on `sysadmin:ph_task`, `ph_threshold` and `ph_group`, in one transaction. A group rename creates the new group, moves its tasks and deletes the old. Without DBA on `sysadmin` (or those rights on `ph_task`) the forms are read only with a note. Clear history deletes the task's `ph_run` rows; the log is `ph_alert` and `ph_run`. Tasks have no steps. Built from documentation, not tested against a server.
23. `CREATE` / `ALTER` / `DROP SCHEDULED QUERY` (one `ALTER` per change: schedule, executed as, enabled, query), run one by one. A rename drops and creates the query (executions and next run lost, new id). Queries of another namespace, or whose name is not a plain identifier, are read only. A query is one statement: no steps. The metastore ages executions out on its own, so there is nothing to clear. Built from documentation, not tested against a server.
24. `CREATE` / `ALTER` / `DROP SCHEDULE | TRIGGER`, `ENABLE_TRIGGER`. A trigger's procedure, arguments or schedule change by dropping and creating it. Superuser only; read only for anyone else. The server keeps only counters, not runs, and has no steps. Built from documentation, not tested against a server (the catalog was checked with the vendor's own client).
25. `sp_sjobcreate`, `sp_sjobmodify`, `sp_sjobcmd` (the SQL in pieces), `sp_sjobdrop`; a scheduled job is enabled and disabled with `sp_sjobcontrol`. Pointing a scheduled job at another job or schedule drops and creates it (new id; history stays under the old id). Users without `js_admin_role` change only their own objects. Clear history is `sp_sjobhistory … drop` (finished runs). Jobs run whole. Built from documentation, not tested against a server; the job list's mapping and the script are explicit pending items (see below).
26. `CREATE` / `ALTER` / `DROP EVENT` (schedules, system event type and conditions, handler, enabled, comment). A new name or `AT` drops and creates the event (new id). Needs `MANAGE ANY EVENT` (DBA before 16). Its runs go to the server message log, not to a table DBine reads, so there is no history to clear. Built from documentation, not tested against a server.
27. Read only: `%SYS.Task` is written only through ObjectScript methods, which SQL does not reach. Changes are made in the Management Portal or `^TASKMGR`. Built from documentation, not tested against a server.
28. Job system: `SP_CREATE_JOB` / `SP_ALTER_JOB` / `SP_DROP_JOB`, with steps and schedules between `SP_JOB_CONFIG_START` and `SP_JOB_CONFIG_COMMIT`, one transaction; steps are rewritten whole when one changes. A rename is `SP_RENAME_JOB` (same job, id, owner, steps and schedules); a DBA may rename another user's job. Operators and alerts are a DBA's. `DBMS_JOB`: `SUBMIT` / `WHAT` / `NEXT_DATE` / `INTERVAL` / `BROKEN` / `REMOVE`. `DBMS_SCHEDULER`: `CREATE_JOB`, `SET_ATTRIBUTE` per attribute, `ENABLE` / `DISABLE`, `DROP_JOB`; a rename drops and recreates the job in its owner's schema (history lost) and is refused for jobs with a program, arguments or a named schedule. DM always starts a job at its first step, so there is no start at a step. Clear history is `SP_JOB_CLEAR_HISTORIES` (a non-DBA clears only their own jobs) and `DBMS_SCHEDULER.PURGE_LOG`. Run now and Stop are `SP_DBMS_JOB_RUN_ASYNC` / `SP_STOP_RUNNING_JOB` and `DBMS_SCHEDULER.RUN_JOB` / `STOP_JOB`. Whether `SP_RENAME_JOB` moves the history rows is not documented. Built from documentation, not tested against a server.
29. `CREATE` / `ALTER` / `DROP JOB`; enabled and comment from 6.5.1. A rename, or removing the end or interval, drops and creates the job (last run, run count and error code lost, new id). `SYS` only. Only the last run is kept, so there is nothing to clear. Built from documentation, not tested against a server.
30. INSERT / UPDATE / DELETE on `DB.DBA.SYS_SCHEDULED_EVENT` in one transaction (disabled flag and mail notice where the server has them). `dba` only. Only the last run is kept. Built from documentation, not tested against a server (the catalog was checked with the vendor's own client).
31. Each save is Snowflake's DDL (`CREATE` / `ALTER` / `DROP` `TASK`, `ALERT`, `TASK GRAPH`), one statement at a time because Snowflake commits each DDL statement. A change to a started graph suspends its root first and resumes it last. Only the owner role, or a role that inherits it, changes or drops an object; another role's objects, a native application's objects and a child task whose root the role can't see show read only and are not deleted (if the role check fails, Snowflake decides). A task graph object's root is deleted only with its graph. Task graph objects are a preview feature: the kind appears only where `SHOW TASK GRAPHS IN ACCOUNT LIMIT 1` works (a refused role keeps the kind with a note; an account without the feature leaves it out with a note). The minimum trigger interval shows only for a task without a schedule. Alerts and task graph objects have Run now (`EXECUTE ALERT`, which runs a suspended alert without resuming it, and `EXECUTE TASK GRAPH`). A graph starts at its root; from any other task Snowflake only retries the last run, and only if it failed or was canceled at that task (`EXECUTE TASK … RETRY LAST`). The history (`TASK_HISTORY`, `ALERT_HISTORY`) is Snowflake's and nothing clears it. Reading it, and the log, needs the session's warehouse already running: DBine never resumes it. Built from documentation, not tested against an account. Run with another configuration is `EXECUTE TASK <root> USING CONFIG = '<json>'`, or `EXECUTE TASK GRAPH <graph> USING CONFIG = '<json>'` for a task graph object and its root's job. Snowflake merges the configuration into the task's or graph's own for that run only, so fields left out keep their values and a deleted field is not removed. A task graph object runs its published version: with unpublished changes the form and the script warn, and a graph never published is published (`COMMIT`) with them before it runs. Run now warns the same.
32. Each save goes through the Jobs API: `jobs/create`; `jobs/update` with only what changed, or `jobs/reset` when the job's parameters or serverless environments change; then the permissions. A workspace admin may change any job; anyone else needs `CAN_MANAGE` or ownership, read from the job's permissions (the tree reads them for the first 200 jobs). The workspace shows a job's permissions only to someone who can manage it, so a refused read counts as no: the form opens read only. Task libraries show only for a task on a cluster (serverless takes its dependencies from its environment) and a cluster's dedicated user only in an access mode that has one; a hidden value is not sent. Start at a task is `run-now` with `only`: that task and every task after it. Clear history deletes each finished run (`runs/delete`); a run in progress cannot be deleted. No scheduler log: a job's runs are its history (the workspace's audit log is the system table `system.access.audit`). Built from documentation, not tested against a workspace. Run with parameters is `run-now`. A job with job parameters shows one field per parameter, with its default, plus new ones, and sends `job_parameters` with only what changed. A job without them shows the task-level fields its kinds of task take (`notebook_params`, `python_params`, `python_named_params`, `sql_params`, `jar_params`, `spark_submit_params`) and sends only what changed. It also picks tasks (`only`) and a pipeline full refresh (`pipeline_params.full_refresh`). A job changed since the form was read is refused.
33. Needs `bigquery.transfers.update` on the project; without it the forms open read only with a note. A scheduled query is a single query, so there is no step to start at, and the Data Transfer Service has no call to cancel a run. Clear history deletes its finished runs (`runs.delete`); a run in progress stays. No scheduler log. Run for past dates is `startManualRuns`: a range of whole past days in UTC (`requestedTimeRange`, from the first day's midnight to the midnight after the last), or once for a past time (`requestedRunTime`, which the query receives as `@run_time`). A query that runs on demand or on Pub/Sub messages only runs once. Days that haven't ended and future times are refused before the request. Built from documentation, not tested: the emulator has no Data Transfer Service and no real project was available.
34. Create, edit and delete follow the database's IAM permissions (`spanner.backupSchedules.create`, `.update`, `.delete`); a note names each missing one. The API has no run, stop or pause for a schedule, a schedule has no steps, and its history is the backups it created, so there is nothing to clear. Built from documentation; the emulator answers `UNIMPLEMENTED`, so only the empty list with its note was tested.
35. Changed in place with `ALTER TABLE … MODIFY QUERY | REFRESH | SQL SECURITY | COMMENT`, `RENAME TABLE` and `SYSTEM START | STOP VIEW` for enabled (the server does not keep a stop across a restart). `MODIFY REFRESH` is sent only when the refresh clause means something else (the order of `DEPENDS ON` and `SETTINGS`, or a setting spelled `true` or `1`, don't count). ClickHouse cannot change a view's target, its own table's engine, its columns or `APPEND` in place: that is a `CREATE OR REPLACE` (refresh state goes; an own table starts empty until the first refresh), or in an Ordinary database a `DROP VIEW` and a `CREATE`, putting the old view back if the server refuses the new one. A view with its own table moved to another database is created there and the old one dropped. Before 24.10 the views are experimental and DBine sets `allow_experimental_refreshable_materialized_view`. A `readonly` user gets the forms read only. Before 23.12 (22.8 tested) there are no kinds, with a note. Run now (`SYSTEM REFRESH VIEW`) and Stop (`SYSTEM CANCEL VIEW`) are the jobs list's. A view is one query: no steps. Clear history, from 25.4 (where `system.query_log` tags each refresh with its view) and for users with `ALTER DELETE` on `system.query_log` (`CHECK GRANT`) who can read it and are not `readonly`, deletes the view's refreshes there; before 25.4 the views have no history to delete. Log: the refreshes in `system.query_log` and the refresher's lines in `system.text_log`, whichever the user can read.
36. `CREATE TASK`, `CREATE OR REPLACE TASK` in place (the task keeps its UUID and last run), `SYSTEM PAUSE | UNPAUSE TASK` for enabled, `DROP TASK`. Proton cannot rename a task: a new name creates the task and drops the old (UUID and last run go). It keeps only each task's last run (a `readonly=1` profile cannot read it), so there is no history to clear and no log. A task is one statement: no steps.
37. `/api/v2/tasks`: `POST` (then one request per label; if one fails the new task is deleted), a `PATCH` of only what changed (the options alone, or the whole Flux when the script, `concurrency` or `retry` changes), labels added and removed, `DELETE`. The form has the `option task` fields (name, `every` or `cron`, `offset`, `concurrency` 1–100, `retry` 1–10); any other field is shown read only and kept as written. Tasks run by a check or a notification rule open read only and are not deleted on their own: deleting one leaves its check pointing at a task InfluxDB then refuses to read, change or delete. Cloud tasks that run an invokable script open read only and can be deleted. Clear history deletes the task's runs from the `_tasks` bucket, which takes write access to it: not offered when the token's authorizations show it lacks it. Each run's log is in the job's history; there is no scheduler-wide log. A task is one Flux script: no steps. Run now and Stop are the jobs list's.
38. `CREATE` / `DROP CONTINUOUS QUERY`. There is no `ALTER`: a change drops the query and creates it again (only the time of its last run is lost; `RESAMPLE FOR` recomputes earlier intervals), and the old one is created again if the server refuses the new. History exists only where `query-stats-enabled` records the runs (the `cq_query` measurement in `_internal`); clearing it deletes the query's series there. Without it there is no history and the list says so. No run now (a continuous query runs only on its schedule), no steps, no log.
39. Created through the HTTP API (the plugin's code uploaded first when given); enabling, disabling and the plugin's code change in place. Anything else deletes the trigger and creates it again (the plugin's in-memory cache goes), and the old one is created again if the server refuses the new. There is no Run now: InfluxDB 3 cannot fire a trigger by hand. The log is the processing engine's (`system.processing_engine_logs`), kept in memory until a restart; InfluxDB 3 has no call to delete it, and a trigger has no run history. No steps. Built from documentation: InfluxDB Cloud and 3 Enterprise were not tested.
40. Continuous queries have no `ALTER`: a change drops the query and creates it again, putting the old one back if the new is refused (IoTDB 1.x and 2.x have only `CREATE`, `SHOW` and `DROP` for them, so no enable, run, stop or history). Pipes: `ALTER PIPE … MODIFY | REPLACE` in place (processor and sink from 1.3, source from 2.0; the pipe keeps its progress), `START` / `STOP PIPE` for enabled; a rename, or the source before 2.0, drops and recreates the pipe, which starts it over. Pipe plugins are created and dropped; a change loads the plugin again from its URI. Credentials in pipe attributes never come back in a form and are masked in scripts. Continuous queries follow `USE_CQ` and pipes `USE_PIPE`, item by item (read only with a note without it); IoTDB's own pipes (`__…`) and the built-in plugins are shown only. IoTDB keeps no history of runs and no scheduler log, has no Run now and no steps. TimechoDB was not tested.
41. There is no `ALTER STREAM`: a change drops the stream and creates it again (its state goes, open windows and progress; the target table and its rows stay), and the old stream is created again if the server refuses the new. Enabled is `PAUSE` / `RESUME STREAM` (up to 3.3.6) or `STOP` / `START STREAM` (3.3.7+ stream engine). The form has each engine's whole `CREATE STREAM` syntax. A stream processes data as it arrives: no run now, no run to stop, no history and no scheduler log in the engine. **Recalculate a time range** (3.3.7+ stream engine; asks for the range, today so far by default): `RECALCULATE STREAM db.s FROM … [TO …]` computes the stream's windows in that range of event time again with the current data, and their results replace the rows the stream wrote to its target table (the script warns). Offered on running streams that are not `PERIOD`-triggered; TDengine refuses those, and streams not yet running. Times are literals in the connection's time zone, the end after the start. The old engine has no recalculation. Tested against TDengine 3.4.3.
42. `CREATE STREAM | TABLE … AS SELECT` and `INSERT INTO … SELECT`, with their properties. A change to the `SELECT` or the properties is a `CREATE OR REPLACE` in place (id, state and offsets kept) when ksqlDB accepts the upgrade. A change to the destination (`WITH`), or a save marked "Recreate the query", is `TERMINATE` + `DROP` (the topic stays) + `CREATE`; an `INSERT INTO` is terminated and started again with the same `QUERY_ID`; state and offsets go (the script warns). ksqlDB checks a statement only when it receives it: if it refuses the new one after the `TERMINATE`, DBine creates the old query again as it was, paused if it was (a `CREATE … AS SELECT` gets a new id), and says so. A recreate is refused before anything runs while other queries read from that stream or table. Enabled is `PAUSE` / `RESUME` (ksqlDB 0.26, Confluent Platform 7.3). Deleting is `TERMINATE`: the stream or table and its topic stay. A query whose statement DBine cannot read opens read only. The query a `CREATE SOURCE TABLE` runs (`CST_…`) offers neither Stop nor the enabled switch: ksqlDB refuses `TERMINATE` and `PAUSE` on it. A persistent query always runs: no Run now, no history, no steps. The log is the errors each query keeps in memory (`queryErrors`), lost on a restart.
43. Reflections: `ALTER TABLE … CREATE RAW | AGGREGATE REFLECTION` (`POST /api/v3/reflection` when created disabled or as an aggregation without dimensions, which SQL cannot say), changed in place with `PUT /api/v3/reflection/{id}` (id and history kept; Dremio materializes it again when its columns change; its type cannot change), dropped by id. The dimension and measure lists show only for an aggregation. Refresh policies (a table's, or its source's): `PUT /api/v3/catalog/{id}` with the entity as it is (its tag guards against a concurrent change; a source's secrets go back masked); deleting a table's policy makes it follow its source's. A table policy has one action, refresh its reflections now (`POST /api/v3/catalog/{id}/refresh`; Dremio Software has no SQL for it). Run now and Stop are the jobs list's. Dremio drops old materializations itself, so there is no history to clear; the log is the reflections' refreshes in `sys.materializations`. Without `VIEW REFLECTION` (Enterprise) the list says it could not read `sys.reflections`. Explicit pending item: a new reflection's columns are typed (an existing one's are picked from its dataset), because the dataset is picked in the same form and offering its columns would mean listing every dataset's columns when the form opens. No steps.
44. Flight SQL has no scheduler protocol, and a reflection's definition and refresh policies cannot be read or kept through SQL alone; capabilities belong to the driver, not to what is behind it. Use the Dremio driver for Dremio (as for [Server jobs](#server-jobs)) and the engine's own driver for Apache Doris.
45. In place where the API has an update (`_transform/<id>/_update`, a watch's PUT with `if_seq_no`, an SLM policy's PUT); what it cannot change (a transform's pivot or latest, continuous to batch, any id) is deleted and created again, and the script and form say what is lost. ILM: a PUT replaces the policy with a new version. A new job's form has a General tab with the type, and each type's own tabs show only for it. Actions: reset a transform (`POST _transform/<id>/_reset`, 8.1+, only a stopped one, `manage_transform`) and acknowledge a watch's actions (`PUT _watcher/watch/<id>/_ack`, only while an action waits, `manage_watcher`). Read only and not deleted: ILM policies Elastic manages and Monitoring's watches (`metadata.xpack.type: monitoring`). A transform Elastic manages opens with a note that an integration update may replace the change. Elastic Cloud's `cloud-snapshot-policy` keeps its id and repository and is not deleted; only its schedule, retention and snapshot options change. Watcher needs a gold or higher (or trial) license; each type needs its `manage_*` privilege, otherwise its forms are read only with a note. Start at a step is for watches: their actions from the chosen one on (`_execute`, the earlier ones skipped, the rest forced past their throttling), with `manage_watcher`. Transforms and SLM policies run whole (a transform starts with the enabled switch). The job kind holds transforms, watches and SLM policies together, so each object says what it offers: Start at a step only on watches, Clear history only on watches and SLM policies. Log: the same sources.
46. Transforms, monitors and ISM policies change in place with `if_seq_no` / `if_primary_term`; a transform's indices, query, groups or aggregations, and any id, are created again. A monitor's inputs and triggers are fields per monitor type. A monitor another plugin manages (a Security Analytics detector's, or one with its own data sources) is read only, marked as a system object and not deleted. ISM, new id: the new policy is created, then the old deleted; with an ISM template the template is added last, so the policy is never missing; if the cluster refuses the template at that step, the policy stays under its new id without it and the error says so. Monitors run whole and transforms and snapshot policies run on their schedule, so there is no start at a step; there is no history to clear. The log is the alerts and each snapshot policy's last run. Open Distro lists no transforms or snapshot policies.
47. A plan is replaced whole, except one that is built in or used by an active repository (the service refuses both; the tree offers neither edit nor delete on them). An active repository changes its plan (paused around the change), its state and its retention; bucket, storage and encryption are fixed at creation. Deleting an active repository archives it and then deletes it without its backups (`remove_repository=false`). Actions: full backup now (`POST …/backup` with `full_backup`; Run now takes an incremental one) and merge all backups now (`POST …/merge` from now back to the oldest backup, in whole days read with its offset, rounded up plus one; at least two backups; not offered on a cloud repository, where the service does not merge). Start at a step runs one task of the plan now (backup, merge or prune). The Backup Service has no call to cancel a running task, so there is no Stop. It rotates its history by size, so there is nothing to clear. Log: Backup Service events (7.1+). Cloud and KMS secrets are masked in the script and never read back. `cluster.backup!read` to see, `cluster.backup!all` to change and to run a task or action. Community has no Backup Service (empty list with a note); eventing functions are not listed. The cloud-repository gating is unit-tested only. Merging between two dates asks for them (the days of the oldest and newest backup by default, the end day proposed only if it leaves at least two backups): the dates are days on the backup nodes' calendar, sent as `offset_start` / `offset_end` days back from today, and at least two backups must fall in the range. Tested against Couchbase 8.0.
48. Create and edit save the `_replicator` document (with its `_rev`; CouchDB restarts from its checkpoint). Credentials never come back (URL without its password, the password kept unless typed, secret headers masked); each endpoint authenticates with nothing, a user and password, or a bearer token (never read back, kept when left empty, switching type drops the old credentials; an `Authorization` header typed in the headers JSON is refused). A transient replication is read only; its delete cancels it. A replication has one step, so Start at a step is refused and Run now runs it again (a new revision of its document). CouchDB keeps the history in memory and has no call to clear it, and has no scheduler log.
49. `INSERT` / `UPDATE` (only what changed) / `DELETE FROM OSchedule`; a new name inserts the event under it and deletes the old record (the run count starts again). Create, edit and delete follow the database's roles. OrientDB cannot stop or pause an event by writing its status (only deleting the record removes it), has no call to run an event on demand, and keeps no run history or log.
50. APOC's jobs live in memory (a restart loses them) and APOC does not report their statement or parameters, so they are typed again. An edit creates the job again: with the same name APOC cancels the old one; with another name the new is scheduled, then the old cancelled. APOC cannot cancel a countdown between two runs, so Stop does not stop it: its pending run re-arms it and replaces any job with its name, until its statement returns 0 or the server restarts. DBine refuses to save a known countdown under its own name, and the form, detail and delete script say so. A login whose only roles are `reader` and `PUBLIC` (Enterprise) cannot create or edit. Without APOC there are no kinds, with a note. APOC keeps neither runs nor steps; no log. The Enterprise role check was not tested (no Enterprise container with APOC).
51. `CREATE` / `ALTER SCHEDULER JOB` (cron and FROM / UNTIL, enable / disable, parameters), `COMMENT ON`, `DROP`. A new name, schema or procedure, a removed bound or every parameter removed creates the job again (run history lost; the script and form say so). Several statements run in one transaction (auto-commit off, `SET TRANSACTION AUTOCOMMIT DDL OFF`, then `COMMIT` or `ROLLBACK`); a server that refuses it gets them one by one. After a failed recreation DBine checks that the old job still exists and says so if the server kept its `DROP`. Privileges come from `SYS.EFFECTIVE_PRIVILEGES` and the schemas the login owns: `CREATE ANY` on the schema to create; the job's owner, or `ALTER` / `DROP` on the job or its schema, to change or delete it; `DATA ADMIN` for anything. Other jobs open read only with a note; if the privileges cannot be read everything is offered and the server decides. `SYS` and `_SYS*` jobs are read only. HANA has no statement to run a job, and its runs are the job's history. Built from documentation, not tested against a server; still to verify: whether scheduler-job DDL is transactional under `AUTOCOMMIT DDL OFF`, `COMMENT ON SCHEDULER JOB`, whether `ALTER … PARAMETERS` replaces the whole list, and how `EFFECTIVE_PRIVILEGES` names a scheduler-job privilege.
52. `PATCH …/refreshSchedule` (and `directQueryRefreshSchedule`): a schedule is edited, never created or deleted (disable it instead), and only its owner may. The form has **Activada**, **Días**, **Horarios** (`HH:MM` on the hour or half hour, at most 8 a day on shared capacity and 48 on capacity), **Zona horaria** (a Windows time zone) and the notification (e-mail on failure or none; service principals only none); for the cache, the frequency or days and times. A disable carries nothing else, as the service requires. The script is comment lines (`// ⚠` warnings, then `// PATCH <url>` and the body). **Actualizar ahora…** is an enhanced refresh on capacity (type, commit mode, parallelism, retries, time limit, tables and partitions, incremental policy and its date; in batches the incremental policy is off, and the script warns that tables with one refresh whole) and a standard one on shared capacity (no fields: it counts against the 8 a day). **Cancelar la actualización en curso** only cancels an enhanced refresh. No steps (a refresh has none to start from), no history to clear (the API has no call) and no scheduler log. Every write is refused on read-only connections before any request. Built from documentation, not tested against a tenant.

PostgreSQL may have several schedulers at once (pg_cron, pgAgent and TimescaleDB, for instance): the Jobs kind lists them all, with the ids of Server jobs, and a new job's form starts with the scheduler to create it in; each scheduler's tabs and lists show only while it is the one picked. A field two schedulers name alike but describe differently stays each one's. The kind's actions, edit and delete show only on the jobs where they apply. PostgreSQL and Greengage without pg_cron, pgAgent or TimescaleDB show no kinds, with a note. Every PostgreSQL-family scheduler runs a job whole (one command or statement, or, for pgAgent, all steps in order), which is why none offers Start at a step.

#### Tested against real servers

- SQL Server 2022 (`dbine-test-sqlserver-agent`) as `sysadmin`, as a `SQLAgentReaderRole` login and with a job made by sysadmin for another login.
- Oracle AI Database 26ai Free 23.26.3 as `SYSTEM`, with `SYS` as `SYSDBA` to raise the job slaves and to own a running job that `SYSTEM` stops by force, and as a login with only `CREATE JOB`; `DBMS_JOB` blocks on the same server.
- PostgreSQL 16 with pg_cron and pgAgent (as superuser and as a plain user), YugabyteDB with pg_cron, TimescaleDB 2.30.1, Apache Cloudberry 2.1.0, CockroachDB 26.3.2 (as root and as a user without admin, with another user's and their own row-level TTL), openGauss, and PostgreSQL and Greengage 7.5.0 without a scheduler.
- MySQL 8.4.11 (as root and as a login with only `EVENT`, on root's event, its own and another plain account's), MariaDB 11.8.9, Apache Doris 4.1.3, StarRocks 4.1.4.
- ClickHouse 26.9 (including an Ordinary database and a user without `ALTER DELETE` on `system.query_log`) and 22.8 (no kinds), Timeplus Proton, InfluxDB 2.9 (including a threshold check's task), 1.8 (the history clear needs a server with query stats and was not run) and 3 Core, IoTDB 1.3.2 and 2.0.5, TDengine 3.3.6 and 3.4.3.9, ksqlDB 7.7.1 (including a source table's query), Dremio OSS and Flight SQL (the refusal).
- Elasticsearch 8.15 (trial license, with a Monitoring-type watch and a `cloud-snapshot-policy` made by the test; basic license), OpenSearch 2.17, Open Distro 1.13, Couchbase Enterprise 8.0, CouchDB 3, OrientDB 3.2, Neo4j 5.26 with APOC and without it.

Built from the vendor's documentation, not run against a real server through DBine (unit and fixture tests only): EDB Postgres Advanced Server, KingbaseES, Fujitsu Enterprise Postgres and the managed pg_cron services, Greenplum with pg_cron, TimescaleDB before 2.30, Azure SQL Managed Instance, SQL Server Express and 2008 R2 / 2012, SQL Server master/target (MSX/TSX) setups, Oracle Autonomous Database, Oracle before 19c and remote destinations, OceanBase, VeloDB, every engine reached through ODBC (Db2, Informix and GBase, Hive, Vertica, SAP ASE, SQL Anywhere, IRIS, Dameng, Altibase, Virtuoso), SAP HANA, Snowflake, Databricks, BigQuery (the emulator has no Data Transfer Service), Cloud Spanner (the emulator answers `UNIMPLEMENTED`), Power BI (the refresh history, run, cancel and schedule edits, with fixtures shaped like Microsoft Learn's samples; no tenant), InfluxDB Cloud and 3 Enterprise, TimechoDB, Dremio Enterprise and Cloud, ksqlDB before 0.26 and Confluent Cloud, ClickHouse 23.12 to 24.9, Neo4j Enterprise roles, Couchbase cloud repositories. The live tests that need an account or an ODBC driver skip without one (`crates/drivers/odbc/tests/scheduler.rs`, the Snowflake and Databricks `tests/scheduler.rs`).

#### Pending in the scheduler designer

These are not engine limits:

- **Actions with parameters:** OpenSearch and Open Distro have no transform start time (the Index Management `_start` takes none) and no Watcher; their monitors' alerts are acknowledged instead. Elasticsearch before 8.7 has no `from` on `_start`, so **Iniciar desde…** isn't offered there.
- **Dremio:** typing a new reflection's columns (note 43).
- **SAP ASE:** the columns of `sp_sjobhelp`'s list are undocumented, so its schedule cannot be rebuilt reliably, and the list mapping is unverified against a server.
- **Doris streaming jobs:** the script and `ALTER JOB` syntax were checked against 4.1.3, but creating one live needs a reachable S3 source, so it was not run end to end.
- **SQL Server, Agent error log:** recycling the log is not offered (note 1).
- The pending items of the jobs list are in [Explicit pending items](#explicit-pending-items).

## Code quality

Code quality ([`code-quality.md`](code-quality.md)) flags problems in the editor of **all engines** except InfluxDB 2, which uses Flux. It is text analysis: it neither queries the server nor adds anything to the driver. The one exception is **Check syntax**, on demand: the server parses the text without running it ([Syntax check](#syntax-check)). Each engine receives the lexical analyzer and the rules of its family, which come from `DriverInfo` (`language`, `dialect`, `id`) in `src-tauri/src/lint/mod.rs`:

| Rule family | Engines |
|---|---|
| SQL (common) | All SQL-language ones |
| T-SQL (in addition to the common ones) | SQL Server, Azure SQL, Fabric, Babelfish and, through ODBC, Sybase ASE and SQL Anywhere (`mssql` or `sybase` dialect) |
| PostgreSQL | Those with the `postgres` dialect: PostgreSQL and its family, and Aurora DSQL |
| MySQL | Those with the `mysql` dialect: MySQL, MariaDB, TiDB, OceanBase and the family |
| Oracle | Oracle and Oracle Autonomous |
| InfluxQL | InfluxDB 1 and InfluxDB 3 |
| CQL (the common SQL ones that apply, plus the CQL ones) | Cassandra, ScyllaDB and Amazon Keyspaces |
| MongoDB | MongoDB, FerretDB and Amazon DocumentDB |
| CouchDB | CouchDB |
| Search consoles | Elasticsearch, OpenSearch and Solr |
| Qdrant | Qdrant |
| Chroma | Chroma |
| Milvus | Milvus |
| Pinecone | Pinecone |
| Weaviate (its gRPC searches, GraphQL and REST) | Weaviate |
| Ahnlich (its own lexical analyzer) | Ahnlich and Ahnlich AI |
| LanceDB (the common SQL ones, plus its own) | LanceDB |
| HelixDB (each unit in its language: the Cypher ones on Cypher statements, the common SQL ones on SQL statements, its own on native queries, none on HTTP requests) | HelixDB |
| Redis | Redis, Valkey and Dragonfly |
| etcd | etcd |
| Cypher | Neo4j, Memgraph and Amazon Neptune |
| DAX (its own lexical analyzer) | Power BI and Fabric semantic models |

**Tested:** the rules of all families and the assignment of engines to families have automated tests over text (`src-tauri/src/lint/tests.rs`, `src-tauri/src/lint/dax/tests.rs` and `src-tauri/src/commands/lint.rs`). Since the analysis does not use the server, there are no tests against real servers and none are needed. What the vector databases' rules rely on (what each server refuses, deletes or bounds by itself) was checked by hand against Qdrant, Chroma 0.5.23, 0.6.3 and 1.x, Milvus 2.6.27, Weaviate, Pinecone Local and HelixDB v0.0.19 containers, and each test says what it found. HelixDB's console is cut into units where its driver cuts it, and a test holds the two to the same cuts.

| Engine | What is missing | Reason |
|---|---|---|
| InfluxDB 2 (Flux) | All rules | Explicit pending item: a Flux lexical analyzer and rules for it are missing. The Flux profile has no rules. |
| SQL engines without a family of their own (SQLite, libSQL, DuckDB, ClickHouse, Snowflake, BigQuery, Databricks, Spanner, Trino, Athena, SAP HANA, Firebird, Db2, Teradata, Vertica and the rest of the ODBC presets) | The engine's own rules | Explicit pending item: they only receive the common SQL rules. Each family's rules are missing. |
| HelixDB | A native selection that reaches every element only through a traversal (`out`, `in`, `both`…), a `union` or a variable, or whose predicate holds for every element because of the data (`$id` is not null) | The analysis doesn't read the data: it follows a native query's selection through the operations that keep every element, and reads predicates on `$label` only. A vector or text search without `k` isn't flagged because the server requires `k`. |
| Cosmos DB, DynamoDB (PartiQL), Couchbase (N1QL), OrientDB, ksqlDB, IoTDB, TDengine | The engine's own rules | Explicit pending item: their languages look like SQL and receive the common SQL rules, but there are no rules of their own for each dialect. |
| Elasticsearch, OpenSearch, Solr | Rules other than `leading-wildcard` and `write-all` | Explicit pending item: rules for their consoles are missing (for example, reads without a filter). |
| Qdrant, Chroma, Milvus, Pinecone, Weaviate, Ahnlich | Reads without a limit (except Chroma's `get`) | Not needed: their searches and scrolls have a default limit, checked against the servers: Qdrant 10, Chroma's `query` 10, Milvus 100, Weaviate the one the server is configured with, Ahnlich's `LISTSTOREENTRIES` 100; Pinecone's `query` requires `topK`. |
| Chroma, Milvus | `write-all` | Not needed: Chroma refuses a delete without `ids` or `where` (0.5, 0.6) or deletes nothing (1.x), and Milvus refuses an empty or always-true delete filter. Qdrant's `points/delete` and Weaviate's batch delete without a filter are refused too; their filters that match everything are flagged. |
| Milvus, Ahnlich | A delete whose filter matches everything only because of the data (Milvus `id >= 0`, Ahnlich `(a != x)` when no entry has `x`) | The analysis doesn't read the data: it flags only the filters that match everything whatever the data. |
| Weaviate | `model-call` in GraphQL sent as a string (`POST /v1/graphql`) | The query is a JSON string there: the rule reads GraphQL written as such, gRPC searches and the REST search API. |
| Power BI (DAX) | `unqualified-column` and `qualified-measure` for names the script doesn't show | The analysis doesn't read the model: `qualified-measure` knows only the measures the script defines (`DEFINE MEASURE`), each with its table, and flags one only when it's written with that table; `unqualified-column` only the columns it writes with their table where only a column fits, in one table. The model's own measures and columns need the explorer's names in the editor, as `unknown-table` and `unknown-column` do for SQL. **Explicit pending item.** |

## Syntax check

Syntax errors come from two places ([`code-quality.md`](code-quality.md#syntax-errors)). The local parser underlines a statement while you type, with each engine's grammar, without asking the server. **Check syntax** (⌘⇧K) asks the server to parse the selection or the whole text without running any of it. Both report syntax errors only.

`CREATE` and `ALTER` of tables and indexes are not checked locally on any engine, and on the server only where the check is a pure parse: SQL Server (`SET PARSEONLY`), ClickHouse and Timeplus Proton (`EXPLAIN AST`) and Google BigQuery (a dry run). Elsewhere DDL is never sent, and never run to check it, not even inside a rolled-back transaction: a `CREATE INDEX` would really build on a large production table. The server reports their errors when the statement runs.

### Underlined while typing

The parser is sqlparser-rs 0.62, with the grammar below. It reads queries, DML, `DROP TABLE`/`VIEW`/`INDEX` and plain `CREATE VIEW … AS` queries, only where DBine is sure it reads them as the engine does (the full list is in [`code-quality.md`](code-quality.md#underlined-while-typing)). An error at or after a construct the parser doesn't follow, although it's valid SQL of the engine, is never underlined: time travel (`AS OF`, `FOR SYSTEM_TIME`), `FOR NO KEY UPDATE`, `WITH ROLLUP`, `INTO OUTFILE`, `NEXT VALUE FOR`, T-SQL's `TOP` in DML and join hints, ClickHouse's `GLOBAL`, `ASOF` joins, sampling, PostgreSQL's XML functions, Oracle's `(+)` and the others in `src-tauri/src/lint/syntax.rs` (`UNSURE`).

| Engine | Parser grammar |
|---|---|
| PostgreSQL, Greenplum, YugabyteDB, TimescaleDB, AlloyDB para PostgreSQL, Cloud SQL para PostgreSQL, Amazon Aurora PostgreSQL, Fujitsu Enterprise Postgres, Apache Cloudberry, Greengage DB, Yellowbrick, Amazon Aurora DSQL | PostgreSQL |
| Amazon Redshift | Redshift |
| MySQL, Amazon Aurora MySQL, Cloud SQL para MySQL | MySQL |
| SQL Server, Azure SQL Database, Microsoft Fabric Data Warehouse, Babelfish for PostgreSQL | T-SQL (statements without `;` too) |
| SQLite, libSQL / Turso | SQLite |
| Snowflake | Snowflake |
| Google BigQuery | BigQuery |
| ClickHouse | ClickHouse |
| DuckDB, Archivos CSV / Parquet / JSON | DuckDB |
| Apache Hive, Apache Impala, Cloudera CDP (Hive por HTTP) | Hive |
| Databricks SQL, Azure Databricks | Databricks |
| Spark Thrift Server, Apache Kyuubi | Spark SQL |
| Oracle, Oracle Autonomous Database | Oracle |
| Teradata | Teradata |

**Tested:** for each grammar, the project's own SQL for its engines gives no syntax error: the statements of the drivers' tests, the create templates, the built-in snippets of their dialect and the sample databases' scripts (`src-tauri/src/lint/syntax_corpus_tests.rs`). Positions, placeholders and what is left alone are in `src-tauri/src/lint/tests.rs` and `src-tauri/src/lint/syntax.rs`. The corpus also holds valid SQL the parser doesn't follow (the constructs above, per grammar), which must not be underlined either. The corpus found the parser short on every engine's table and index DDL (column types, table, index and partition options), so that DDL is left alone on all of them; the forks with a grammar of their own left the list (below).

### Not underlined while typing

| Engine | Reason |
|---|---|
| CockroachDB, RisingWave, Materialize, EDB Postgres Advanced Server, KingbaseES, openGauss | Their own grammar on top of PostgreSQL's (time travel, streaming, Oracle compatibility): their extensions would read as errors. |
| MariaDB, TiDB, OceanBase (MySQL), SingleStore, StarRocks, Apache Doris, VeloDB | Their own grammar on top of MySQL's (system versioning, `AS OF TIMESTAMP`, load labels…): their extensions would read as errors. |
| Denodo, CrateDB, H2 (servidor PostgreSQL) | Their own SQL behind PostgreSQL's protocol. |
| Databend, GreptimeDB, Manticore Search | Their own SQL behind MySQL's protocol. |
| SAP ASE (Sybase), SAP SQL Anywhere | T-SQL variants the parser doesn't follow. |
| Timeplus Proton | Streaming SQL. |
| Actian Ingres, Actian Zen (Pervasive PSQL), Altibase, Amazon Athena, Amazon DynamoDB, Apache Calcite Avatica, Apache Drill, Apache Ignite 2, Apache Ignite 3, Apache IoTDB, Apache Phoenix, Archivos dBase (DBF), Arrow Flight SQL, Azure Cosmos DB, Couchbase, CUBRID, Dameng (DM), Dremio, Exasol, Firebird, GBase 8s, Google Cloud Spanner, HeavyDB (OmniSciDB), IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS, IBM Informix, IBM Netezza, InfluxDB 1 (InfluxQL), InfluxDB 3 (SQL), InterSystems Caché, InterSystems IRIS, ksqlDB, LanceDB, Machbase, Microsoft Access, Mimer SQL, MonetDB, NuoDB, Ocient, ODBC (genérico), OpenLink Virtuoso, Oracle NetSuite (SuiteAnalytics Connect), OrientDB, Presto, Progress OpenEdge, SAP HANA, SAP MaxDB, SQream DB, Starburst, TDengine, TimechoDB, Trino, Vertica | The parser has no grammar for their SQL. |

### Check syntax on the server

The check runs on a read-only session of its own, closed afterwards, on at most 1,000 statements. It sends statements for 30 seconds at most, one round trip each: the ones left come back as not verified (time), with what was checked so far; a server that doesn't answer within 60 seconds fails the check. Nothing runs, so production connections ask nothing. A statement left out on purpose (below) comes back as not verified, with why: a mark on it and the message say so. The result counts as verified only the statements the server says it parsed.

| Engine | How | Statements sent |
|---|---|---|
| SQL Server, Azure SQL Database, Microsoft Fabric Data Warehouse | `SET PARSEONLY ON`, each batch alone, then `SET PARSEONLY OFF`. A probe first checks the server honours it; a server that doesn't gets no check. | Every batch, DDL included, except one that could switch PARSEONLY off and run the rest: it names a parse-mode word (`PARSEONLY`, `NOEXEC`, `FMTONLY`, `SHOWPLAN`) anywhere, a string or a comment too, in any letter case and with any invisible character between its letters (the server skips some inside a keyword), or holds a carriage return without a line feed or a space-like Unicode character (where the server could end a comment or a word elsewhere than DBine). It's left out, with why. |
| PostgreSQL, CockroachDB, Amazon Redshift, Greenplum, YugabyteDB, TimescaleDB, KingbaseES, AlloyDB para PostgreSQL, Cloud SQL para PostgreSQL, Amazon Aurora PostgreSQL, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, openGauss, Apache Cloudberry, Greengage DB, Yellowbrick | A protocol prepare (a Parse message: one statement, never run), closed afterwards. A connection that uses only the simple query protocol gets no check. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `VALUES`, `TABLE`. |
| Amazon Aurora DSQL | A protocol prepare, as on PostgreSQL. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `VALUES`, `TABLE`. |
| MySQL, MariaDB, Amazon Aurora MySQL, Cloud SQL para MySQL, TiDB, SingleStore, OceanBase (MySQL) | A server prepare (`COM_STMT_PREPARE`: one statement, never run), closed at once. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `REPLACE`. |
| Oracle, Oracle Autonomous Database | `EXPLAIN PLAN` under DBine's own statement id; its `PLAN_TABLE` rows are removed afterwards. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. DDL, PL/SQL and SQL*Plus commands are never sent: on Oracle, parsing DDL runs it. |
| SQLite | A prepare, never stepped. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `REPLACE`, `VALUES`. Never a `PRAGMA`: some act while they're prepared. |
| libSQL / Turso | The server's `describe`: prepared, never stepped. | The same as SQLite; never a `PRAGMA`. |
| DuckDB, Archivos CSV / Parquet / JSON | A guarded prepare of one statement: a text DuckDB reads as several is left unchecked and none of it runs (DuckDB's own prepare runs every statement but the last). | `SELECT`, `WITH`, `FROM`, `VALUES`, `PIVOT`, `UNPIVOT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. |
| ClickHouse, Timeplus Proton | `EXPLAIN AST`: a pure parse, nothing looked up or run. | Every statement, DDL included. |
| Trino, Presto, Starburst | `EXPLAIN (TYPE VALIDATE)`: analysed, never run. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. |
| Google BigQuery | A dry run: validated, never run nor billed. | Every statement, DDL and DML included. |
| Snowflake | `EXPLAIN USING JSON`: compiled, never run. Sent as one statement and only one (`MULTI_STATEMENT_COUNT=1`), whatever the account's default. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. |
| Databricks SQL, Azure Databricks | `EXPLAIN` through the statements API: analysed, never run. A stopped SQL warehouse starts, as for the estimated plan. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. |
| Google Cloud Spanner | `queryMode: PLAN` in a single-use read-only transaction: planned, never run. | `SELECT`, `WITH`. DML and DDL aren't sent. |
| Firebird | A prepare, freed afterwards, never executed. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. DDL and PSQL blocks aren't sent. |
| SAP HANA | A prepare, dropped afterwards, never executed. | `SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`. |

Each driver sends the user's statement as it is; the only text DBine adds is the fixed `EXPLAIN …` prefix and, on Oracle, its own statement id (`DBINE_` and digits). The one exception is an Oracle statement with bind-like names (`:x`): its `EXPLAIN PLAN` goes through an anonymous block that builds the text from quoted chunks, with every `'` doubled, and runs it with `EXECUTE IMMEDIATE`, as DBine already runs such statements in the editor. Each driver has a test with a statement holding `'`, `"`, `\` and `;`.

### Without the server check

| Engine | Reason |
|---|---|
| Babelfish for PostgreSQL | Its `PARSEONLY` depends on its escape-hatch settings. |
| Denodo, RisingWave, Materialize, CrateDB, H2 (servidor PostgreSQL) | They parse SQL of their own behind PostgreSQL's protocol: not verified that their Parse reports a syntax error as PostgreSQL's does, without running anything. |
| StarRocks, Apache Doris, VeloDB, Databend, GreptimeDB, Manticore Search | Not verified that their prepare parses the whole statement. |
| Amazon Athena | Athena runs its `EXPLAIN` as a query execution of its own. |
| The ODBC engines: ODBC (genérico), IBM Db2 (LUW), IBM Db2 for i (AS/400), IBM Db2 for z/OS, SAP ASE (Sybase), SAP SQL Anywhere, Apache Hive, Apache Impala, IBM Informix, Teradata, Vertica, Exasol, IBM Netezza, Altibase, CUBRID, Dameng (DM), GBase 8s, Ocient, Spark Thrift Server, Apache Kyuubi, Cloudera CDP (Hive por HTTP), MonetDB, OpenLink Virtuoso, Actian Ingres, Mimer SQL, InterSystems IRIS, InterSystems Caché, Progress OpenEdge, Actian Zen (Pervasive PSQL), SQream DB, SAP MaxDB, Microsoft Access, Archivos dBase (DBF), NuoDB, HeavyDB (OmniSciDB), Machbase, Apache Ignite 2, Apache Ignite 3, Oracle NetSuite (SuiteAnalytics Connect) | The ODBC bridge has no prepare-only call yet, and Db2's `EXPLAIN` leaves rows in its explain tables. **Explicit pending item.** |
| Dremio, Apache Drill, Apache Phoenix, Apache Calcite Avatica, Arrow Flight SQL, ksqlDB, TDengine, InfluxDB 1 (InfluxQL), InfluxDB 3 (SQL), Azure Cosmos DB, Couchbase, OrientDB, Amazon DynamoDB, Apache IoTDB, TimechoDB, LanceDB | **Explicit pending item:** no parse-only call is wired yet. |
| A SQL Server that ignores `SET PARSEONLY` | Detected on each check, which then says it isn't available. |

The editor says the check isn't available on these engines, and on an older driver host or Bastion that doesn't know the call.

### Tested against real servers

Each driver's live test (`tests/syntax.rs`, `#[ignore]`) checks that a text mixing a valid query, a syntax error, writes and DDL gives exactly the expected issue, that nothing ran (the rows its writes touch stay as they were and the table its DDL creates doesn't appear), and that a statement naming a missing table isn't a syntax error. It ran against:

- SQL Server 2022, which also checks that the server honours `SET PARSEONLY`, and that batches hiding `SET PARSEONLY OFF` behind a lone carriage return, NBSPs or a plain line, sent on a read-write session, are left out: the table they would drop is still there;
- PostgreSQL 16.15 and CockroachDB; the Aurora DSQL driver against a PostgreSQL 16 server (Aurora DSQL has no local server);
- MySQL 8.4.11, MariaDB 11.8.9 and TiDB;
- Oracle Database 26ai Free;
- libSQL server, ClickHouse 26.9, Trino and Firebird;
- the Google BigQuery and Cloud Spanner emulators. The BigQuery emulator's dry run accepts anything and the Spanner emulator can't return a syntax error (it answers "failed to marshal error message"), so there the tests check only that nothing ran and what was sent: every statement went to a BigQuery dry run, and only the queries were planned on Spanner (its DML and DDL aren't sent). The syntax error itself wasn't checked against either service.

SQLite and DuckDB are tested against the library DBine ships, in the crates' regular tests. **Not checked live:** Snowflake, Databricks SQL and Azure Databricks, SAP HANA, YugabyteDB, Amazon Redshift, Presto and Timeplus Proton (no account or server was available; their tests skip without one). The other engines of each family run the same code as the one tested and weren't checked one by one.

## Document the database

**Document the database…** ([`database-docs.md`](database-docs.md)) and its scheduled task step work in **all engines**: the document is built from what the engine reports through the contract (`list_objects`, `database_schema`, `columns`, `definition`), so each engine comes out with what it has. It adds no methods to the driver. It runs in a read-only session.

**Tested:** a file-based SQLite database, with keys, an index, `CHECK`, a view and a trigger, documented in HTML and in Markdown and as a task step (automated test); and PostgreSQL against the `dbine-test-postgres` container (a test marked as ignored, run by hand). In the other engines there are no tests of the document itself: each part uses the same calls as the explorer, with the support and the tests of their sections.

| Engine | What is missing | Reason |
|---|---|---|
| Those without foreign keys (`capabilities().foreign_keys` false: for example Cassandra and ScyllaDB, MongoDB, CouchDB, Couchbase, Cosmos DB, Redis, Neo4j, ClickHouse, Athena, Dremio, InfluxDB, IoTDB and Aurora DSQL) | Foreign keys and the diagram lines | The engine has no foreign keys; the diagram's tables are left without lines. |
| Those in [Engines without dependencies](#engines-without-dependencies) | **Used by** | The engine has no foreign keys or objects with code that depend on others; the option shows disabled. |
| Those that do not return the code of an object type (`has_definition` false for that type) | Source code of that type | The engine has no text to return; the document lists it without code. |
| Any | Diagram with more than 150 tables per schema | Diagram limit (`DIAGRAM_MAX`): with more tables one diagram per schema is built and the one that exceeds the maximum is left without a diagram, with a warning. Explicit pending item: a diagram that can be trimmed or paginated. |
| Any | Diagram in Markdown | The diagram is an SVG inside the HTML; Markdown does not carry it. |

## Query builder

**Design query…** ([`query-builder.md`](query-builder.md)) is in all **SQL and CQL** language engines. The other languages (documents, key-value, graphs, Flux) do not have it, because there is no `SELECT` to build. Table names, quotes and the row limit come from each driver's **View data** query (`Session::browse_query`); what that text does not say (joins, grouping, `HAVING`, operators) is per dialect in `features()` of `src-tauri/src/commands/query_builder.rs`. It adds no methods to the driver.

**Tested:** the queries generated for SQL Server, PostgreSQL, Oracle, MySQL, MS Access, Cosmos DB, CQL and ksqlDB have automated tests over the SQL text, and a join runs end to end against SQLite. There are no tests against real servers of the other engines.

What each engine offers (what is not in the table it offers in full: `INNER`, `LEFT`, `RIGHT` and `FULL`, `GROUP BY`, `HAVING`, the six aggregates, `DISTINCT`, `ORDER BY`, limit, `OR` groups and the thirteen operators):

| Engine | What is missing | Reason |
|---|---|---|
| MySQL and its family, MS Access | `FULL OUTER JOIN` join | The MySQL dialect (MySQL, MariaDB and the family) and Access have no `FULL OUTER JOIN`. Access also nests each join in parentheses. |
| SQLite and libSQL before 3.39 | `RIGHT` and `FULL` | `RIGHT` and `FULL JOIN` arrived in SQLite in 3.39; the builder reads the server version. |
| Couchbase (N1QL), HeavyDB | `RIGHT` and `FULL` | Explicit pending item: the builder only generates `INNER` and `LEFT`, but the code does not record the engine's reason; it still has to be confirmed with the vendor's documentation. |
| Sybase ASE, CUBRID, Ignite, NuoDB, OpenEdge, Zen, Machbase, NetSuite (ODBC) | `FULL OUTER JOIN` | Explicit pending item: the builder only generates `INNER`, `LEFT` and `RIGHT`, but the code does not record the engine's reason; it still has to be confirmed with the vendor's documentation. |
| Cosmos DB, DynamoDB (PartiQL), InfluxDB 1, IoTDB, TDengine, ksqlDB, OrientDB | Joins | They query one container, measurement, device, stream or class at a time; the builder leaves a single table on the canvas. |
| Cassandra, ScyllaDB, Amazon Keyspaces | Joins, `GROUP BY`, `HAVING`, `DISTINCT`, `OR` groups, `COUNT DISTINCT` and operators other than `=`, `<`, `<=`, `>`, `>=` and `IN` | The builder generates single-table CQL. A filter outside the primary key adds `ALLOW FILTERING`, with a warning that it scans the table. |
| Cosmos DB | `HAVING`, `COUNT DISTINCT`, `IS NULL` and `IS NOT NULL` | Explicit pending item: the code does not record the engine's reason; it still has to be confirmed with the vendor's documentation. |
| DynamoDB (PartiQL) | `GROUP BY`, `HAVING`, aggregates, `DISTINCT`, `ORDER BY`, `LIKE` and `NOT LIKE`; the row limit | Explicit pending item: the code does not record the engine's reason. DynamoDB's **View data** query carries no row limit. |
| InfluxDB 1 | `HAVING`, `DISTINCT` and operators other than the six comparisons; ordering only by `time` | Explicit pending item: the code does not record the engine's reason. |
| IoTDB | `GROUP BY`, `HAVING`, `DISTINCT` and `COUNT DISTINCT` | Explicit pending item: the code does not record the engine's reason. |
| ksqlDB | `DISTINCT`, `ORDER BY` and `COUNT DISTINCT` | Explicit pending item: the code does not record the engine's reason. |
| OrientDB | `HAVING` and `COUNT DISTINCT` | Explicit pending item: the code does not record the engine's reason. |
| TDengine, MS Access | `COUNT DISTINCT` | Explicit pending item: the code does not record the engine's reason. |
| Power BI (DAX) | **Design query…** | **Explicit pending item** (decision D7): the builder writes `SELECT` with joins; a DAX builder (columns, measures and filters into `SUMMARIZECOLUMNS` and `TREATAS`) is a different design. |

## Copy a subset

**Copy a subset…** ([`data-subset.md`](data-subset.md)) is in the table menu of all engines (with objects that have columns and can be browsed). The source and target can be different engines: the structure of the missing tables is converted with `dbine_schema`. It adds no methods to the driver: it uses `database_schema`, `Driver::filtered_browse` (the `IN` key filter), `table_ddl`, `insert_script` and `update_script`. The source is read in a read-only session.

**Tested:** SQLite to SQLite (automated tests): a table with children, parents and masking, a foreign key cycle with a composite key, and the rejections (same source and target, read-only target, production without confirmation). PostgreSQL to PostgreSQL against the `dbine-test-postgres` container (a test marked as ignored, run by hand). The other engines have no tests of their own.

| Engine | What is missing | Reason |
|---|---|---|
| Those without foreign keys (documents, key-value, time series: see the list in [Document the database](#document-the-database)) | Parents and children | There are no foreign keys to follow: the chosen table or collection is copied, with its filter and masking. |
| Those that do not filter on the server (see [Per-column filters](#per-column-filters-on-table-data)) | Filter on the starting table, and finding parents and children by key | The copy asks the driver for the filters (`filtered_browse`); where the driver does not apply them, the copy may fail with that error. Redis and etcd are the cases that section declares without a filter on the server. |
| Engines without a condition language (those that are neither SQL nor CQL) | **Condition** | Only the **By column** filter, that of the data grid, is offered. |
| Any, with a target of another engine | Tables that cannot be created | If converting the structure to the target engine fails, the table is marked **cannot be copied** with the error and blocks the copy: it has to be created in the target beforehand. |
| Power BI | Being the target | A model has no row API or table DDL from DBine. As a source it works: `filtered_browse` with `IN` finds parents and children through the relationships. |
| Any | Copying more than 2,000,000 rows, or more than 1,000,000 from the starting table; undoing a partial copy | Limits of the feature: rows are gathered in memory before being written, and there is no transaction around the copy. Explicit pending item: copying in batches without gathering everything in memory. |

## Optimize query

**Optimize query** ([`query-optimizer.md`](query-optimizer.md)) is in the editor of **all engines**. It has four parts, which depend on the engine in different ways: the rewrite **rules** (per language and dialect), the **suggested indexes** (from the estimated plan), the **AI alternatives** (any engine: the query, the structure and the plan are sent, never rows) and **Compare** (it runs with `Session::execute` and the export's row sink, in a read-only session). It adds no methods to the driver: it uses `explain`, `supports_explain`, `database_schema` and `table_ddl`.

**Tested:** SQLite, with automated tests, the rules, the comparison (also the one that detects a non-equivalent version) and the suggested indexes. Against the `dbine-test-*` containers there are tests marked as ignored, run by hand: PostgreSQL (suggested indexes and comparison), SQL Server (the missing index the engine reports) and MongoDB (`COLLSCAN` and `$where`). The other engines have no tests of their own.

| Engine | What is missing | Reason |
|---|---|---|
| Cosmos DB, DynamoDB (PartiQL), ksqlDB, IoTDB, TDengine, InfluxDB 1 (InfluxQL), OrientDB, Couchbase (N1QL) | Rewrite rules | Their language lacks the constructs the rules rewrite (subqueries, `UNION`, joins in their general form) or treats `NULL` in its own way. The AI alternatives and their own remain. |
| Non-SQL languages, except MongoDB (CQL, Cypher, Redis, etcd, Flux, Elasticsearch, OpenSearch, Solr, Qdrant, Chroma, Pinecone, Milvus, Ahnlich, CouchDB) | Rewrite rules | Explicit pending item: there are no rules for those languages. The AI alternatives and their own remain. |
| MongoDB, FerretDB, Amazon DocumentDB | All rules except `mongo_where` | Explicit pending item: only `$where` is rewritten, and only if it is comparisons of fields with constants joined by `&&`. |
| All SQL engines except PostgreSQL (and its family), MySQL (and its family), SQL Server and Oracle | `function_to_range` rule | Explicit pending item: each dialect's date literal (`date_sql`) still has to be written. |
| Those that give no plan: Redis, Valkey, Dragonfly, etcd, IoTDB, FerretDB, Qdrant, Chroma, Pinecone, Milvus, Ahnlich, Ahnlich AI, Weaviate, InfluxDB 2 (Flux), and through ODBC Exasol, CUBRID, Informix, GBase 8s, Altibase, Db2 for i, Ingres, Mimer, Caché, Zen, Access, dBase, NetSuite and OpenEdge | Suggested indexes, **Plan warnings** and the cost in **Compare** | The engine has no execution plans or does not deliver them through the available protocol. The reason for each is in [Execution plans](#execution-plans). **Compare** still measures times and result. |
| All except SQL Server | Index suggested by the engine itself | Only SQL Server reports missing indexes in its plan. In the others, the suggestion comes from a full scan of a table that the query filters or joins by columns that no index starts with (in MongoDB, a `COLLSCAN`). |
| Those that write data (`INSERT`, `UPDATE`, `DELETE`, and everything non-SQL that writes) | Execution in **Compare** | A query that writes is never run: only its estimated plan is compared. In non-SQL languages the read-only session rejects the write. |
| Power BI (DAX) | Suggested indexes and **Plan warnings** | The REST APIs return no plan and VertiPaq has no indexes. The DAX rewrite rules (`dax_*`, from the code quality matches; unit tests over text in `src-tauri/src/optimizer/dax.rs`, no tenant to run **Compare** against), the AI alternatives and **Compare** (times and result, on a read-only session) work. |

## Search

**Search in database…** ([`search.md`](search.md)) works in **all engines**. Names come from `list_objects` and columns from `database_schema` (if the engine does not give it, the search continues with names and code). Code is searched in two ways with the same result: through the engine's catalog in a few queries (`Session::search_code`) or, where the driver does not implement it, by reading each object's definition with progress and partial results. It runs in a read-only session.

Fast path through the catalog, according to each `search.rs`:

| Engine | What is read from the catalog | What is left for object-by-object reading |
|---|---|---|
| SQL Server, Azure SQL | `sys.sql_modules` (views, routines, triggers), filtered on the server with `LIKE` | Sequences, synonyms, types and full-text catalogs, one at a time |
| PostgreSQL and its family | `pg_get_viewdef`, `pg_get_functiondef` and `pg_get_triggerdef`, one query per type, filtered with `LIKE`/`ILIKE` | Sequences, types and synonyms (they are built from several catalogs). CockroachDB, the streaming engines, CrateDB, H2, Redshift and Denodo: everything, because their sources only come out one at a time (`SHOW CREATE`) |
| Oracle | `DBMS_METADATA.GET_DDL` of views, routines, packages and triggers in one query, and of tables in another, filtered with `DBMS_LOB.INSTR`; types, sequences and synonyms from `ALL_SOURCE`, `ALL_SEQUENCES` and `ALL_SYNONYMS` | Everything, if a bulk read fails (for example, without privilege on `DBMS_METADATA`) |
| SAP HANA | `DEFINITION` of views, procedures, functions and triggers, unfiltered on the server (they are NCLOB) | Tables and sequences (`GET_OBJECT_DEFINITION`, one call per object), synonyms and table types |
| Firebird | `RDB$RELATIONS`, `RDB$PROCEDURES`, `RDB$FUNCTIONS`, `RDB$PACKAGES`, `RDB$TRIGGERS`, `RDB$GENERATORS` and `RDB$FIELDS`, unfiltered on the server | — |
| ClickHouse | `system.tables` (tables, views, dictionaries, streams) and `system.functions`, filtered on the server | — |
| BigQuery | `INFORMATION_SCHEMA.TABLES` and `ROUTINES` (the `ddl`) | Objects without `ddl` in `INFORMATION_SCHEMA`; in the emulator, everything |
| Snowflake | `FUNCTIONS`, `PROCEDURES` and `SEQUENCES` of `INFORMATION_SCHEMA` | Tables, views, streams and tasks (`GET_DDL`, one call per object) and overloaded routines |
| Databricks | `routine_definition` of the functions | Tables, views and materialized views (`SHOW CREATE TABLE`, one statement per object) |
| ODBC presets | Each preset's definition queries, run once for all objects | Types whose source is not a query (`SHOW …` in Hive, Impala, Spark and Teradata; `GET_DDL(?)`; Netezza) and the generic preset, which guesses `INFORMATION_SCHEMA` |
| Power BI | One metadata read, matched in DBine: measure, calculated column and table, calculation item, user-defined function, RLS filter and partition (M) expressions, where the account's tier gives them. A measure's type and format string, which its definition tab shows below the expression, aren't searched: they would match every measure | — (the hits' lines match the definition tab) |
| All the others (MySQL and family, SQLite, libSQL, DuckDB, Trino, Athena, Spanner, Cassandra, MongoDB, etc.) | — | Everything, object by object. Explicit pending item: a catalog path; drivers that do not have it read each definition separately and take longer on databases with thousands of routines. |

Without definitions to read, only names and columns are searched: engines whose object types have no code (key-value, time series, most document ones).

**Tested:** the code of the catalog paths asserts, in each `search.rs`, that it gives the same results as reading object by object; I have no record of tests of search against real servers.

## Find a value in the data

**Search in database… › Data** ([`search.md`](search.md#find-a-value-in-the-data)) looks for a value in the data of every table in scope, one table at a time, on a read-only session of its own. The contract is `Session::search_values` (plugin call 65): a driver with its own search overrides it, and where it doesn't, the app takes the generic SQL statement (`value_search::sql`) on the engines it serves and the grid's server-side filters (`value_search::by_filter`) on the others. On every path the value is data, never query text: a bound parameter, the engine's own escaped literal, or a JSON value. Binary columns are never candidates. The limits hold in the contract too (`ValueSearch::row_limit`, 1 to 1,000 rows; `ValueSearch::time_limit`, up to 600 s), whatever a caller sends.

**Column types.** Each engine's own type names map to text, numbers, dates, UUID and JSON: DynamoDB's `S` and `N`, Solr's default schema types (`string`, `text_*`, `pint`, `plong`, `pfloat`, `pdouble`, `pdate`…), InfluxDB's tags and its unsigned fields, Arrow's `Utf8` and dictionary-encoded tags, kdb+'s `symbol` and `guid`, HelixDB's `date_time`, Manticore's `uint`, Access's `LONGCHAR`, `CURRENCY` and `GUID`, dBase's `MEMO`, and TDengine's `BINARY(n)` (a VARCHAR there). Lists, maps, booleans, binary and geometry aren't searched. InfluxDB 2 reports no type for its fields, so only its tags are searched.

**Generic SQL: one statement per table.** One `SELECT` ORs a predicate per candidate column and adds a `CASE WHEN … THEN 1 ELSE 0 END` flag per column, so DBine knows which column matched; the row limit takes the dialect's form (`LIMIT`, `TOP`, `FETCH FIRST`, Firebird's `FIRST`). The pattern is one bound parameter, reused by every text predicate; a number and each date bound are parameters of their own. An engine that can't bind (PostgreSQL's driver, among others) gets the same statement with its own escaped literals (`Driver::param_literal`). The read-only session the search runs on passes bound values through, after checking the statement as a read, except on dialects with dollar-quoted strings (PostgreSQL, DuckDB and their kind), where its check can't see the `$N` placeholder the server sees: those get literals.

- **Case:** case-insensitive is `ILIKE` on PostgreSQL and its family, ClickHouse and Snowflake, with the value as typed (ILIKE folds both sides), and `LOWER(x) LIKE` elsewhere, with the value lowercased character by character as `LOWER` folds the column (a Greek word's final `Σ` becomes `σ`, never `ς`). **Match case** is a plain `LIKE`, and DBine checks the text hits again, since a case-insensitive collation (MySQL, SQL Server) ignores case in `LIKE`.
- **Text columns:** `LIKE`. For **Exact**, blank-padded `char` columns are compared trimmed (`RTRIM`). SQL Server's `text` and `ntext` are cast to `nvarchar(max)`. Sybase's `text` and `unitext` go without `LOWER`, which Sybase refuses there, so their case follows the column's collation.
- **Numbers:** `=` for **Exact**; for the other modes, the number's text with `LIKE`. PostgreSQL's `money` compares as `numeric` (it has no `=` with a number).
- **Dates:** a range, `c >= start AND c < end`, of the day, minute or second written.
- **UUID** and **JSON** columns: their text with `LIKE` (JSON always as contains).
- **Left out:** SQL Server's and Sybase's `timestamp` (a row version) and Oracle's `LONG`, which can't be compared.

| `LIKE` escaping | Dialects | Escaped in the value | Clause |
|---|---|---|---|
| `!` | every other dialect | `!`, `%`, `_`; also `[` on SQL Server and Sybase | `ESCAPE '!'` |
| `\` | ClickHouse, BigQuery, Spanner, Hive, Spark SQL, Phoenix | `\`, `%`, `_` | none (`\` is the engine's escape) |

| Dialect | A number or UUID as text | JSON as text |
|---|---|---|
| PostgreSQL | `CAST(c AS text)` | `CAST(c AS text)` |
| MySQL | `CAST(c AS CHAR)` | `CAST(c AS CHAR)` |
| SQL Server | `CAST(c AS nvarchar(max))` | the same |
| Sybase | `CAST(c AS varchar(255))` | — |
| Oracle | `TO_CHAR(c)` | `JSON_SERIALIZE(c)` |
| ClickHouse | `toString(c)` | `toString(c)` |
| BigQuery, Spanner | `CAST(c AS STRING)` | `TO_JSON_STRING(c)` |
| Snowflake | `CAST(c AS VARCHAR)` | `TO_JSON(c)` |
| Trino | `CAST(c AS varchar)` | `json_format(c)` |
| Databricks, Spark SQL, Hive | `CAST(c AS STRING)` | `to_json(c)` |
| SQLite | `CAST(c AS TEXT)` | the same |
| Informix | `CAST(c AS LVARCHAR)` | the same |
| Any other | `CAST(c AS VARCHAR(4000))` | the same |

It serves PostgreSQL and its family; MySQL and MariaDB and their family (Manticore apart); SQL Server and its family, Sybase, Oracle; SQLite, libSQL, DuckDB, Firebird, SAP HANA, ClickHouse; BigQuery, Spanner, Snowflake, Databricks, Athena, Trino, Dremio, Drill; Flight SQL, Phoenix, InfluxDB 3, LanceDB, Aurora DSQL; and the ODBC presets but Microsoft Access and Archivos dBase (DBF), whose SQL has no `CASE` expression and no `ESCAPE` clause.

**Through each engine's own grid filter, one query per candidate column.** The filters are the ones the grid applies on the server (`Driver::filtered_browse`, see [Per-column filters on table data](#per-column-filters-on-table-data)), with that engine's case: text by equality, contains or starts with; numbers only for **Exact**; dates as a range. A column whose filter the engine refuses, or whose query fails, is skipped and the other columns go on; a table where every column fails is listed as skipped (error), with the engine's reason. Every text and UUID hit is checked again in DBine, since a server's filter may match more than the value. Unlike the grid, the search never filters loaded rows in DBine.

- Apache Cassandra, ScyllaDB, Amazon Keyspaces: text only by its exact value. CQL's `LIKE` needs a SASI or SAI index on the column, and the grid's filter doesn't use one, so contains and starts with are refused and those columns skipped.
- Amazon DynamoDB, CouchDB, Apache Solr, OrientDB, InfluxDB 1 (InfluxQL), InfluxDB 2 (Flux), Apache IoTDB, TimechoDB, TDengine, KDB+, Power BI, HelixDB, Manticore Search (`REGEX()` for text instead of `LIKE`), Microsoft Access, Archivos dBase (DBF).
- Neo4j, Memgraph, Amazon Neptune: the node is one column; the hit shows the property found inside it.
- Power BI: a value that looks like a date (`2024-01-05`) is compared as a date, so on a text column it finds nothing. Explicit pending item: the grid's filter gets no column type, and a DAX form that works on both types hasn't been checked against a tenant.
- Ahnlich and Ahnlich AI: exact only (their `WHERE` has no contains or starts with).

**Own search** (`search_values` in each driver's `value_search.rs`). The rows or documents each engine returns are checked again in DBine, which drops what isn't the value (an analyzer match, an over-matching pattern) and keeps **Match case** honest; a case-insensitive search can only find what the server returned.

| Engine | Request | Text | Numbers | Dates | Notes |
|---|---|---|---|---|---|
| Elasticsearch, OpenSearch, Open Distro for Elasticsearch | One `_search` per index; `bool.should` with a clause per field | Analyzed fields (`text`, `match_only_text`, `search_as_you_type`): one `multi_match`, `phrase` (exact, contains) or `phrase_prefix` (starts with). `keyword`, `wildcard`, `constant_keyword` and UUID fields: `term`, `wildcard` or `prefix`, with `case_insensitive` (Elasticsearch 7.10+ and OpenSearch; before 7.10 they compare with case) | Exact only (`term`) | `range`; DBine checks a date in ISO text, and a date in any other form (epoch milliseconds or seconds, `basic_date`, a custom `format`) is taken as the server's range found it, since the hit doesn't carry the field's format | In analyzed text it searches words and phrases, not substrings: `cme` doesn't find `Acme`. Objects and `flattened` fields aren't searched; their leaves are fields of their own. An index name with a character the server would read as syntax (`,`, `*`, `/`, `:` for another cluster…), `.`, `..`, or a leading `_`, `-` or `+` is refused |
| MongoDB, FerretDB, Amazon DocumentDB (and Cosmos DB for MongoDB) | One `find` per collection with an `$or` of the fields | `$regex` with the value escaped (`^v$`, `v`, `^v`), `$options: "i"` unless **Match case** | Exact only | `$gte` / `$lt` on dates | Objects aren't searched. Fields whose name starts with `$` are skipped (in a filter they'd read as operators) |
| Couchbase | One `SELECT` per collection, the value an N1QL string literal | `LOWER(d.f) LIKE` (`\` escapes; plain `LIKE` with **Match case**) | `=` for **Exact**; `TOSTRING` with `LIKE` otherwise | A range over ISO text | JSON as contains in `ENCODE_JSON` |
| Azure Cosmos DB | One query per container | `STRINGEQUALS`, `CONTAINS`, `STARTSWITH`, with their ignore-case argument | `=` for **Exact**; `ToString` otherwise | A range over ISO text | JSON as contains in `ToString` |
| Redis, Valkey, Dragonfly | The whole keyspace, the keys **Key pattern** finds: `SCAN` (with `TYPE` on Redis 6+), strings by `MGET`, hashes by `HSCAN` | Every mode and case, checked in DBine | As text | As text | Strings and hashes only; other types' values aren't read, and binary values are never hits. At most 100,000 keys (every key `SCAN` returns counts, whatever its type), 10,000 fields of one hash, and the time limit: past them, what was found is shown and the status line says the search stopped early |
| etcd | The keys under **Key pattern** (a prefix inside the connection's), 1,000 a page with their values | Every mode and case, checked in DBine | As text | As text | Binary values are never hits. At most 100,000 keys and the time limit, as Redis |
| Qdrant | One `scroll` per collection; `filter.should` with a condition per payload key | `match.text` in every mode: without a full-text index on the key, a case-sensitive substring; with one, by words | Exact only (`match.value`; a `range` for decimals) | `range` | Objects aren't searched |
| Milvus | One `entities/query` per collection; `filter` joins the fields with `or` | `==` or `like` (`%`, `_`, `\` escaped), case-sensitive | Exact only | — (Milvus has no date type) | JSON fields aren't searched |
| Weaviate | One `SEARCH` per collection; the properties' filters joined with `Or` | `Equal`, `Like` with `*v*` / `v*`, matched as the property is tokenized (`word` lowercases); several words or punctuation go as `Equal` on all the words | Exact only (`Equal`) | `GreaterThanEqual` and `LessThan` | "Starts with" a partial word over word-tokenized text may find nothing |
| Chroma | The `get`, at most twice per collection | The document by `$contains` in every mode, case-sensitive; metadata by `$eq`, exact only | Metadata by `$eq`, exact only | — | Chroma finds text inside documents only, never inside metadata values |
| Pinecone | One metadata read per index (`fetch_by_metadata`, or the fixed-vector query where the server lacks it), an `$eq` per key | Exact only | Exact only | — | Pinecone compares whole values only: contains and starts with stop with an error that says to choose **Exact** |

**Engines without it** (each table is listed as skipped, with the reason):
- Faiss: it reads by id and searches by vector, and has no filter by values.
- ksqlDB: its queries wait for new rows instead of reading stored ones.

**Tested against real servers** (each driver's `tests/value_search.rs`, ignored by default; each test deletes what it made):
- The generic SQL statement (`finds_values_literally`: case both ways, `%`, `_`, quotes and `\` in the value, a hostile column name, numbers, dates, binary columns left out): PostgreSQL, MySQL, MariaDB, SQL Server, Oracle, ClickHouse, SQLite and DuckDB. On PostgreSQL, MySQL and SQL Server an interrupted search leaves the session usable for the next table. PostgreSQL also finds `money` by its number and a Greek word ending in `Σ` without case; MySQL and MariaDB find a value with `\` on a session with `NO_BACKSLASH_ESCAPES`.
- The grid-filter path: PostgreSQL (forced through it) and Cassandra 5.
- Own searches: Elasticsearch 8.15.3, OpenSearch 2.17.1 and Open Distro 1.13.3 (dates in ISO, epoch milliseconds and a custom format); MongoDB 7; Couchbase Server Community; the Cosmos DB emulator (vnext-preview); Redis 7, Valkey and Dragonfly; etcd 3.5.17; Qdrant, Milvus 2.6.27, Weaviate, Chroma and Pinecone Local.
- **Pending verification with a server:** the Pinecone service. FerretDB, DocumentDB and Cosmos DB for MongoDB run MongoDB's request, and the grid-filter engines other than Cassandra their tested grid filters, but their value search hasn't been run against them. The other SQL dialects are covered by the statement's unit tests per dialect.

## Health check

The **Health check** ([`health-check.md`](health-check.md)) works in **all engines** with the common checks, which use what DBine already reads (Monitor, processes and backups). Each driver can add its own with `Session::health_checks`; engines without checks of their own show only the common ones. It runs in a read-only session and the fix scripts are only opened in a query.

| Common check | Engines that do not have it | Reason |
|---|---|---|
| Connections and cache hits | Those without Monitor (`capabilities().monitor` false) | Without Monitor there are no connection or cache metrics. See [Server monitor](#server-monitor). |
| Long queries, locks and open transactions | Those without a process list (`capabilities().processes` false) | Without processes there is nothing to measure. See [Processes](#processes). |
| Last backup | Those without their own backups (`Driver::backup()` empty) | Without engine backups there is no history to query. See [Backups](#backups). |

In Qdrant the **Last backup** check counts only full-storage snapshots: a collection's snapshots belong to that collection, not to the connection's database (`default`), so they don't count. In Milvus 3.0 it reads the snapshots of the database's collections; Milvus 2.x has none.

Own checks (one `health.rs` per driver):

| Engine | What it checks | What it does not |
|---|---|---|
| SQL Server, Azure SQL | Configuration, statistics, unused indexes, untrusted constraints, foreign keys without an index, heaps, disabled indexes | What requires `VIEW SERVER STATE` or does not exist in Azure is skipped |
| PostgreSQL and family | Autovacuum, dead tuples, *wraparound*, unused, invalid and duplicate indexes, foreign keys without an index, tables without a primary key, sequences | Vacuum and dead tuples, in CockroachDB and YugabyteDB (their storage has no `VACUUM`) and in the MPP variants (the coordinator's counters do not see the segments); *wraparound* in openGauss (its XIDs are 64-bit). Specific: CockroachDB (automatic statistics), Redshift (stale statistics and unsorted rows) |
| MySQL, MariaDB, TiDB, OceanBase | Tables without a primary key, MyISAM, unused and redundant indexes, fragmentation, foreign keys without an index, mixed collations | Unused indexes: without counters (`performance_schema` or `userstat` off) it is skipped, and in OceanBase it is skipped because it keeps counts without a start date. Fragmentation: not in Aurora (its storage does not report that space). Foreign keys without an index: not in OceanBase, InnoDB and TiDB create one by themselves |
| Oracle | Invalid objects, unusable indexes, tablespaces, statistics, foreign keys without an index, tables without a primary key, sequences, recycle bin | What needs `DBA_` views without access is skipped |
| SAP HANA | Invalid objects, *delta* merge, tables without a primary key, virtual tables without statistics | What needs monitoring views without access is skipped |
| Firebird | Distance between transactions, forced writes, index statistics, inactive indexes, tables without a primary key | — |
| ClickHouse | Partitions with too many parts, detached parts, replicas, mutations, tables without TTL | Old versions, Timeplus or without access to `system`: each check that fails is skipped |
| Snowflake | Time Travel, *clustering*, retained dropped tables, *warehouses* that do not suspend | Cost and maintenance only, with `SHOW`: no *warehouse* is woken and no data is read |
| BigQuery | Large unpartitioned tables, partition filter, expiration, billing model, *time travel* | Cost and maintenance only, with the REST API (free metadata, no jobs) |
| Databricks | Auto-stop, predictive optimization, deleted file retention, non-Delta tables | Large tables without *clustering*: the size requires `DESCRIBE DETAIL` on a *warehouse*, and this check uses none |
| ODBC: Db2 LUW, Sybase ASE, Informix and GBase 8s | See [`health-check.md`](health-check.md) | Db2 for i and z/OS, Teradata, Vertica and the other presets: their catalogs are not read yet (explicit pending item); the generic preset does not know the engine |
| Power BI | A refresh that failed (the error code only) or none in 7 days, a disabled schedule, measures in an error state (SemanticError, EvaluationError, DependencyError, SyntaxError, Error, Invalid), bidirectional, many-to-many and inactive relationships, auto date/time tables (advice: turn *Auto date/time* off in Desktop), calculated columns on tables over 1 million rows, columns over 10 % of the model's memory, RLS roles without members on models that need an effective identity, the model's size against its capacity's limit | Each check is skipped, and listed under **Could not be checked**, when the account can't read what it needs (history, schedule and write-permission checks; memory checks need model admin; the size limit needs the SKU). The fixes are advice, never scripts: DBine doesn't edit models. No Monitor connections, processes or backups checks |
| HelixDB | Whether the server is ready for queries (a `fenced` or `failed` storage is critical); elements whose index work the server holds back; every check of `GET /v2/diagnostics` with its fix. | A Helix Cloud gateway serves neither `/healthz` nor `/v2/diagnostics`: there it shows one informational line. Live on v0.0.19. |
| Weaviate | Liveness and readiness; each node's status and operational mode; whether the Raft cluster is synchronized; shards in `READONLY` (each with the request that puts it back to `READY`); vectors waiting for their index and the batch queue; shards with fewer replicas than their collection asks for and, in a cluster, collections kept on one node only; a connection without a key and a key sent over plain HTTP | What the connection's key can't read (the nodes, the cluster) is noted as a check that couldn't be made and the rest still run. Live on 1.41, with and without a key; a cluster of several nodes was not tested (explicit pending item). |
| Qdrant | What the server notes in `/issues` (fields without an index, too many collections); collections that are red, grey or yellow, optimizer errors and collection warnings; indexing off (`indexing_threshold` 0) and the optimizer off (`max_optimization_threads` 0); payload fields without an index on collections of 10,000 points or more, and indexes on a field no point has; more than 1 GiB of vectors in RAM without quantization, and in-RAM vectors against the machine's RAM; no API key, or a key sent over plain HTTP to a non-loopback host; exceeded quotas; in a cluster, dead replicas and `replication_factor` 1 (cluster checks: unit tests with answers shaped like Qdrant's; the test server isn't a cluster). Each has its fix where one exists | The per-collection checks look at the first collections in alphabetical order and say how many were reviewed. What needs a manage key (the telemetry, the metrics) is skipped with a key per collection |
| Chroma | The server's own healthcheck (its executor, for reads and searches, and its log client, for writes, ready); no API key, or a key sent over plain HTTP; per collection: emptied (its records deleted, its size kept), never written (no embedding yet, so no size), metadata keys whose inverted index is off (a `where` on them fails) and the document's full-text index off (a `where_document` fails); where the server reports it (Chroma Cloud), writes its indexes haven't taken in yet (`indexing_status`; the local server doesn't implement it, so it isn't checked there). Each has its fix where one exists (Chroma 1.4.4 live; the Chroma Cloud check is untested there) | Chroma keeps no metrics: there is no memory or load figure to check |
| Pinecone | Indexes that failed to start, are disabled, or are still starting or scaling; deletion protection off; pod indexes nearly full (the fix is the next pod size) and dedicated read nodes nearly full or in error; serverless indexes with records and no backup or backup schedule, when the project lists its backups (the fix is a weekly schedule); pod indexes, which Pinecone keeps for older projects; empty indexes; vector indexes that can be converted into document indexes (the fix is the conversion); the API key sent over plain HTTP to a host that isn't this machine. Each has its fix where one exists (a console request) | Whether the key has the permissions each fix needs isn't checked: the server answers. Pinecone Local has no backups API, so that check isn't shown there. |
| LanceDB | Small files that a compaction would merge (2 or more small fragments is a note, 10 or more a warning), too many fragments (100 or more), deleted rows still on disk (a warning from 10% of what the table holds) and, per index, rows it doesn't cover yet (a warning from 10% of its rows or from 100,000 rows). Each has its fix: the `OPTIMIZE` of that table (`COMPACT`, or `INDEX`), with `OPTIMIZE … INDEX` first when a compaction finds unindexed rows | Everything a server would report: LanceDB is embedded, so the checks read the tables' manifests only. The first 500 tables are reviewed, and a note says when there are more |
| Faiss | Twelve checks over the index files: indexes DBine can't read or that are damaged, untrained ones, HNSW saved without their vectors (critical), indexes without ids of their own, ones that can't remove vectors, PQ and SQ that keep only an approximation, IVF with empty or lopsided lists, IVF that search one list (`nprobe` 1), a fields file that isn't valid JSON, ids in it that the index doesn't have, and a LangChain `.pkl` beside an index (never opened). Each has its fix where there is one | Everything a server would report: Faiss is a library, so the checks read the files only |
| Milvus | Collections that aren't loaded or are still loading; vectors without an index; indexes whose build failed and indexes with many rows waiting for their build; the database's forced denials of writes or reads and its quotas; memory or disk at 90% or more; authentication off; credentials sent over plain HTTP; `root` with its factory password; with the management port, components with an error and the metadata store or message queue reported unhealthy | Each has its fix where one exists (load, drop and make an index again, flush). Checks that need the management port are skipped without it. Live on 2.6.27 (the `root` password check on a server with authorization). |
| Ahnlich, Ahnlich AI | The latency of `PING` (slow from 500 ms, critical from 2 s); the memory left to the allocator (a warning under 20% free, critical under 10%: Ahnlich keeps everything in memory and refuses writes past its limit); a server that asks for no authentication (the connection got in without a user); stores of 100,000 entries or more without an algorithm index, with a fix that makes an HNSW index; in a cluster, nodes the leader can't reach (the DB only). Live | CPU, request rates and timings: Ahnlich reports none. |
| All the others (Cassandra, MongoDB, Redis, Neo4j, DuckDB, SQLite, etc.) | Only the common ones | Explicit pending item: there are no checks of their own; what is worth checking in each one still has to be defined |

Each own check is a separate query: if it fails (old version, permissions), it is skipped and listed under **Could not be checked**.

## Test data

**Generate test data…** ([`test-data.md`](test-data.md)) works in the engines that **insert from DBine with `insert_script`**. The generators live in DBine; the driver only provides the insert script, the columns and, where they exist, the foreign keys. It appears in the tables of connections that are not read-only.

These have their own `insert_script`: Ahnlich, Ahnlich AI, Athena, BigQuery, Cassandra, ClickHouse, Cosmos DB, Couchbase, CouchDB, Databricks, Dremio, DynamoDB, Elasticsearch, etcd, Firebird, HelixDB, SAP HANA, ksqlDB, Milvus, MongoDB, MySQL and its family, Neo4j, ODBC, Oracle, OrientDB, Phoenix, PostgreSQL and its family, Pinecone, Qdrant, Chroma, Redis, Solr, Snowflake, Spanner, SQL Server, TDengine, Trino and Weaviate. The rest use the standard `INSERT` of SQL engines (SQLite, libSQL, DuckDB, Flight SQL, Aurora DSQL…).

**Tested:** end to end, only SQL Server (`DBINE_TEST_SQLSERVER_URL`, a test marked as ignored that is run by hand). The other engines have no tests of their own for this feature.

| Engine | What is missing | Reason |
|---|---|---|
| Apache Drill | Everything | Drill has no `INSERT`: tables are created with `CREATE TABLE AS SELECT`. |
| Power BI | Everything | A model has no row API (see [Power BI](#power-bi-semantic-models)). |
| InfluxDB 1, 2 and 3 | Everything | Flux has no insert language, InfluxQL has no `INSERT` over the HTTP API and InfluxDB 3's SQL is read-only: points are written with *line protocol*. Explicit pending item: generating and sending *line protocol*. |
| ksqlDB | Inserting into topics | ksqlDB does not insert into topics: it has to be done into a stream. |
| IoTDB | Tables without a `Time` column | IoTDB needs the timestamp to insert rows. |
| CouchDB | Views | Documents are not inserted into a view. |
| Those without foreign keys | **From the referenced table** and automatic foreign keys | The engine has no foreign keys to read; columns are filled with the generator by name or type. |
| Any | Uniqueness against existing rows and unique keys other than the primary | The generator only verifies a column's primary key, and only against what it generated itself. Explicit pending item: reading `UNIQUE` constraints and existing rows. |
| Any | Undoing an interrupted generation | Rows are inserted 500 at a time without a global transaction: the batches before the error remain. |

## Database properties

**Properties…** ([`database-properties.md`](database-properties.md)) appears in engines with the `database_properties` capability. Each driver (`properties.rs`) reports its own and only offers what the server reports, so an option from a newer version appears only if it exists. Changing a property generates the engine's script, which is reviewed and confirmed with the warnings before being applied; on read-only connections they are only seen. Fields with suggestions from the server (collations, locations…) are the same as in **New database** (see [Create databases: options](#create-databases-options)).

Data only, with nothing to change:

| Engine | Reason |
|---|---|
| DuckDB | It does not store per-database settings: `SET` and `PRAGMA` belong to the instance or the session, and how a database is attached is fixed by `ATTACH`. |
| Redis, Valkey, Dragonfly | They do not store per-database settings: `CONFIG SET` changes the whole server. |
| SAP HANA | The "database" is a schema and HANA has no `ALTER SCHEMA`: the owner is set on creation and the other settings live in tables, partitions and columns. |
| Informix and GBase 8s (ODBC) | The logging mode is changed with `ondblog`/`ontape` and a level-0 backup, not with SQL. |
| Memgraph | The storage mode and isolation have their own statements outside this dialog. Explicit pending item: offering them. |
| HelixDB | Read-only: HelixDB's configuration is environment variables read when the server starts, and its API changes none. |
| Neo4j Community | It has no `ALTER DATABASE`. |
| libSQL | Only `user_version`: the server manages the journal (always WAL), page size and vacuum, and rejects those `PRAGMA`s and `VACUUM`. |
| FerretDB, Amazon DocumentDB | FerretDB has no `profile` command; in DocumentDB the *profiler* is defined in the cluster parameter group and writes to CloudWatch Logs. |
| Dremio (spaces and homes) | They only have a name; sources do have refresh policies. |
| Spanner with PostgreSQL dialect | They are shown but not changed: the driver speaks GoogleSQL. |
| Cosmos DB without its own throughput | With per-container or *serverless* throughput there is no database offer to change. |

Power BI shows a model's facts (workspace, capacity, storage mode, compatibility level, who configured it, data sources, the query API in use, the metadata tier and what it can't read) and edits only its **description**, through Fabric (write permission on the model; public cloud; not for **Mi área de trabajo**). The rest isn't editable from the REST APIs without writing the model's definition.

Milvus shows each database's properties: replicas, resource groups, the maximum number of collections, the disk quota, the write and read locks (forced denials), the time zone and any other property as JSON, since Milvus keeps any key it is given. Databases are created and dropped too. Live on 2.6.27.

Qdrant (one database, `default`) shows the server's facts and its resource quotas (Qdrant 1.18 and later), which are edited as one JSON object because `PUT /quotas` replaces the whole configuration.

Chroma shows a database's id, its tenant and its collections, the server's facts (the API version, the largest batch, base64 embeddings) and the connection's key (`/auth/identity`: its user, its tenant and the databases it reaches). Everything is read-only: a Chroma database has only its name, which doesn't change (checked live on 1.4.4).

Pinecone shows a namespace: its records in each index and, where the server describes namespaces (API 2025-10 and later, serverless), its size and indexed fields. A namespace has no settings, so there is nothing to change.

LanceDB shows, for each namespace, where the connection points and, per table, its version and history, the Lance file format, its rows and files. What is edited is each table's configuration (Lance's key-value config, where the auto cleanup of old versions lives) and its schema's metadata, each as a JSON object of texts; saving runs `ALTER TABLE … REPLACE CONFIG` or `REPLACE METADATA`, which leaves exactly the keys given.

Ahnlich and Ahnlich AI (one database, `default`) show what the server says about itself, read-only: its settings (the memory limit, persistence, authentication, the clients it takes) are command-line options of `ahnlich-db` and `ahnlich-ai` when they start, and the protocol reads back only the memory and changes none.

Weaviate (one database, `default`) shows what `GET /v1/meta` says about the server (version, host name, license edition, the largest gRPC message) and its modules, each with its name or its settings (a backup module's folder). It is read-only: Weaviate's settings are its environment variables, read when it starts, and its API changes none.

With properties that are not offered even though they are shown: Firebird (read-only, forced writes and *sweep* interval go through the services API, which the client used does not have; encryption needs a plugin and a key that a connection does not see), Athena (its DDL does not change the description or the location, nor remove properties), Databricks (storage root, isolation and catalog type do not change through SQL), TDengine (`MAXROWS` and `KEEP_TIME_OFFSET`: 3.3 rejects the first and takes the second without applying it) and Couchbase (type, storage engine and conflict resolution are not edited after creating the *bucket*; auto-compaction and encryption at rest are left out).

Without the feature:

| Engine | What is missing | Reason |
|---|---|---|
| Amazon Neptune | Everything | Settings live in the cluster parameter group (AWS API), not behind openCypher. |
| Databend | Everything | Its `ALTER DATABASE` only renames. |
| Manticore | Everything | It has no databases. |
| Denodo, CrateDB, H2 | Everything | They have no databases that DBine manages. |
| Apache Drill, DynamoDB, Aurora DSQL, Elasticsearch, OpenSearch, etcd, Flight SQL, ksqlDB, Phoenix, Solr, Trino | Everything | Explicit pending item: they have no `properties.rs`, and the code does not record whether the engine has per-database properties. |

**Tested:** I found no tests of this feature against real servers in the `properties.rs` files reviewed, except for the unit ones that some drivers have; what was implemented from the vendor's documentation cannot be distinguished in the code.

## Rename with impact

**Rename…** ([`rename.md`](rename.md)) changes an object's name
and recreates the code that names it, in a single script. The contract is
in `crates/dbine-driver/src/rename.rs` (`Driver::rename_spec` and
`Driver::rename_script`); the search and rewrite of dependents are
common to all engines. Each driver fills in its row when it implements the
feature and tests it against a real server; until then the explorer does
not offer **Rename…** in that engine.

| Engine | Status | What it renames | Dependents the engine updates by itself | How the rewritten ones are put back | Limits |
|---|---|---|---|---|---|
| PostgreSQL (and Aurora, AlloyDB, Cloud SQL, Timescale, Yugabyte, Greenplum, Cloudberry, Greengage, EDB, KingbaseES, Fujitsu, openGauss) | yes | table, view, materialized view, sequence, type, domain, function, procedure, trigger, column, index, constraint, schema (`ALTER … RENAME TO`, `RENAME COLUMN`, `RENAME CONSTRAINT`, `ALTER FUNCTION f(args) RENAME TO` once per overload, `ALTER TRIGGER t ON table RENAME TO`) | views, materialized views, triggers, foreign keys, indexes, `BEGIN ATOMIC` functions | plpgsql/sql functions and procedures: `CREATE OR REPLACE`; in a transaction (YugabyteDB: no transaction) | dynamic `EXECUTE` stays manual; the table's own indexes, constraints and sequences keep their name; `search_path`s that name the schema are not updated |
| CockroachDB | yes | same as PostgreSQL (index: `ALTER INDEX table@index`) | foreign keys and indexes | views and functions that use the object: they are dropped before and created after (they lose permissions) | DDL is committed statement by statement (`autocommit_before_ddl`): no transaction; a trigger function that names the table prevents renaming it |
| Amazon Redshift, Yellowbrick | yes (no live test) | table, view (Redshift: with `ALTER TABLE`), column, schema | foreign keys | views: `CREATE OR REPLACE` | no indexes, constraints or routines; no transaction |
| Materialize, RisingWave | yes | table, view, materialized view, source, sink, index, schema | views, materialized views and sinks | — | no columns; no transaction |
| CrateDB | yes | table, view (`ALTER TABLE … RENAME TO`), column (5.5+) | — | views: `CREATE OR REPLACE` | no schemas, indexes or constraints; no transaction |
| H2 (servidor PostgreSQL) | yes | table, view, column, index, constraint, schema | — | views: `CREATE OR REPLACE` | no transaction |
| Denodo | no | — | — | — | it does not modify objects through SQL: views are defined in Denodo |
| Amazon Aurora DSQL | yes (no live test) | tables, views and sequences (`ALTER TABLE\|VIEW\|SEQUENCE … RENAME TO`), functions (`ALTER FUNCTION f(args) RENAME TO`, each overload), table and view columns (`RENAME COLUMN`) and constraints (`RENAME CONSTRAINT`) | views | `CREATE OR REPLACE` (SQL functions) | it does not rename indexes, schemas or domains (it has no `ALTER INDEX`, `ALTER SCHEMA` or `ALTER DOMAIN`); each DDL statement goes in its own transaction: it is not atomic |
| SQL Server, Azure SQL | yes | table, view, procedure, function, trigger, column, index, constraint (`sp_rename`; a module is renamed with `sp_rename` and then `CREATE OR ALTER` with the new header, because `sp_rename` does not change the stored text) | foreign keys, indexes and constraints of the renamed object | `CREATE OR ALTER` (keeps permissions); views with SCHEMABINDING are dropped before and created after; in a transaction | no schemas or synonyms; a column used by CHECK constraints or filtered indexes is renamed by dropping and recreating them in the same batch; if a computed column uses it, it is not renamed |
| Microsoft Fabric Data Warehouse | yes (no live test) | table, column (`sp_rename`) | — | `CREATE OR ALTER`; no transaction | no views, routines, indexes or constraints |
| Babelfish for PostgreSQL | yes | table, view, procedure, function, column (`sp_rename`; procedures and functions are dropped and created with the new name) | CHECK constraints and computed columns when renaming a column | dropped before and created after (they lose permissions); in a transaction | no triggers, constraints, indexes, schemas or synonyms |
| MySQL, Aurora MySQL, Cloud SQL para MySQL | yes | table and view (`RENAME TABLE`), column (`CHANGE COLUMN` with the full definition: it works in all versions), index (`RENAME INDEX`, MySQL 5.7+) | foreign keys and indexes; checks on the column are dropped and added again with the new name in the same `ALTER TABLE` | views, routines and triggers: they are dropped and created again (they lose permissions) | no constraints (databases: see [Renaming a database](#renaming-a-database)); DDL without a transaction; a foreign `DEFINER` requires `SET_USER_ID` (`SET_ANY_DEFINER` since 8.2) or `SUPER`; a text column's own collation has to be added by hand |
| MariaDB | yes | table and view (`RENAME TABLE`), column (`CHANGE COLUMN` with the full definition), index (`RENAME INDEX`, 10.5+) | foreign keys, indexes and checks | views, routines and triggers: `CREATE OR REPLACE` | no constraints (databases: see [Renaming a database](#renaming-a-database)); DDL without a transaction; a foreign `DEFINER` requires `SET USER` or `SUPER`; a text column's own collation has to be added by hand |
| TiDB | yes | table and view (`RENAME TABLE`), column (`CHANGE COLUMN`), index (`RENAME INDEX`) | foreign keys and indexes; checks on the column are dropped and added again | views: `CREATE OR REPLACE` | no databases or constraints; DDL without a transaction |
| StarRocks, Apache Doris, VeloDB, GreptimeDB | yes | table (`ALTER TABLE … RENAME`) | — | views: dropped and created again | no views, columns or indexes |
| SingleStore, Databend, OceanBase (MySQL) | yes (no live test) | table (SingleStore: `ALTER TABLE … RENAME TO`; Databend and OceanBase: `RENAME TABLE`) | — | views and routines: dropped and created again | no views, columns or indexes |
| Manticore Search | no | — | — | — | the engine does not rename tables from SQL |
| Oracle, Oracle Autonomous Database | yes | table, view, column, index, constraint, sequence, private synonym and trigger with the engine's `RENAME` (views, sequences and synonyms: only when connected as the schema's owner); procedures, functions and packages by recreation (`CREATE` with the new name and `DROP` of the old one) | foreign keys, indexes and checks; views and code are left `INVALID` | `CREATE OR REPLACE [FORCE]`: they are left `VALID` without recompiling; what depends on them recompiles by itself when used | DDL commits by itself (no transaction); it does not rename users (schemas), public synonyms, materialized views or types; recreating a routine loses its permissions; hints in comments are not touched |
| SQLite | yes | tables and virtual tables (`ALTER TABLE … RENAME TO`), columns (`ALTER TABLE … RENAME COLUMN`, 3.25+), views, triggers and indexes (created with the new name and the old one dropped) | when renaming a table or a column: views, triggers, indexes, CHECK and foreign keys (with `legacy_alter_table` OFF; the script turns it off beforehand) | drop and create, in a transaction; when renaming a view, the views and triggers that use it are rewritten | it fails if there is already a broken view in the database; it does not rename constraints, attached databases or the automatic PRIMARY KEY/UNIQUE indexes |
| libSQL / Turso | yes | same as SQLite (`ALTER TABLE … RENAME TO / RENAME COLUMN`; views, triggers and indexes by recreation) | when renaming a table or a column: views, triggers, indexes, CHECK and foreign keys | drop and create, in a transaction (Hrana 3 servers); when renaming a view, the views and triggers that use it are rewritten | as SQLite; the server rejects `PRAGMA legacy_alter_table` and the script does not send it |
| DuckDB | yes | tables (`ALTER TABLE … RENAME TO`), views (`ALTER VIEW … RENAME TO`), columns (`ALTER TABLE … RENAME COLUMN`) | indexes and CHECK; views and macros do not | `CREATE OR REPLACE` after the change, in a transaction | it rejects renaming a table with indexes or referenced by a foreign key, and a column that is indexed or in a foreign key; it does not rename indexes, sequences, macros, types or schemas |
| Archivos CSV / Parquet / JSON | no | — | — | — | views are regenerated from the folder's files on each connection: the file is renamed |
| MongoDB | yes | collections (`renameCollection`), views (dropped and created with `db.createView`), fields (`updateMany` with `$rename`) | — | views that depend: `viewOn`, `$lookup.from`, `$graphLookup.from`, `$unionWith.coll`, `$out` and `$merge` are rewritten, and dropped and created (they store no data or lose permissions: roles grant by name); when renaming a field, the indexes that use it are dropped and created with the new field and the validator is changed with `collMod` | it is not transactional; renaming a field rewrites every document that has it; `_id`, time series collections and their time or metadata field are not renamed; fields used by views are listed and not rewritten; roles with privileges on the old name are not updated |
| FerretDB | yes | collections (`renameCollection`), fields (`updateMany` with `$rename`) | — | when renaming a field, the indexes that use it are dropped and created with the new field | it has no views; it does not store validators; it is not transactional; renaming a field rewrites every document that has it |
| Amazon DocumentDB | yes (no live test) | collections (`renameCollection`), fields (`updateMany` with `$rename`) | — | when renaming a field, the indexes that use it are dropped and created with the new field; the validator is changed with `collMod` | it has no views; it is not transactional; renaming a field rewrites every document that has it |
| Azure Cosmos DB | no | — | — | — | it does not rename databases or containers; a field cannot be renamed on the server side (the `UPDATE` goes document by document, by `id`, and does not delete fields) |
| Couchbase | yes | fields (`UPDATE ks SET b = a UNSET a WHERE a IS NOT MISSING`) | — | the GSI indexes that use the field are dropped after the `UPDATE` and created with the new field; SQL++ functions are listed and not rewritten | it does not rename buckets, scopes or collections; an index serving the `WHERE` is required (the field's or the primary); it is not atomic |
| CouchDB | no | — | — | — | it does not rename databases; a field could only be renamed by rewriting each document from the client with its `_rev` |
| ClickHouse | yes | tables, views, materialized views, dictionaries (`RENAME TABLE\|DICTIONARY`), columns (`ALTER TABLE … RENAME COLUMN`) and databases with the Atomic engine (`RENAME DATABASE`, from the database's node) | the table's skip indexes and CHECK | `CREATE OR REPLACE`; a materialized view without `TO` is left empty because it is replaced empty | it does not rename key columns or those a materialized view reads (a server-side guard stops it); it does not detect `Distributed` tables or dictionaries that read it; it is not transactional |
| Timeplus Proton | yes | streams, views, materialized views (`RENAME STREAM`) and columns (`ALTER STREAM … RENAME COLUMN`) | — | dropped before and created after; a re-created materialized view loses what it stored | it does not rename databases or the stream key's columns; it does not detect external streams or dictionaries; it is not transactional |
| Cassandra, ScyllaDB | yes | primary key columns (`ALTER TABLE ks.t RENAME a TO b`) | — | — | it does not rename ordinary columns, tables, keyspaces, types or functions; the server rejects a column with a secondary index (DBine warns beforehand) or used by a materialized view |
| Amazon Keyspaces | no | — | — | — | its `ALTER TABLE` has no `RENAME` |
| Elasticsearch, OpenSearch, Open Distro | yes | index by copy (`PUT /old/_block/write` → `POST /old/_clone/new` → wait for the copy → `DELETE /old`, or `_aliases` with `remove_index`); alias (`_aliases` atomic remove+add) | the index's aliases: they move to the new one in the same atomic step | — | the clone copies the data (it takes time, uses disk) and the index does not accept writes while it lasts; fields are not renamed (it requires reindexing); data streams are not renamed |
| Apache Solr | yes | core in standalone mode (CoreAdmin `RENAME`) | — | — | the core's folder keeps the previous name; in SolrCloud it is not renamed (`RENAME` only adds an alias) and the server rejects it |
| Qdrant | yes (aliases only) | alias (`rename_alias`, one atomic request: searches using the old name stop finding it at that moment) | — | — | collections aren't renamed (Qdrant has no API for it; the error suggests an alias or a copy) and neither are payload fields (every point keeps its own keys) |
| Chroma | yes (collections) | collection, in place: one `PUT /collections/<c>` with its `new_name` (its id, records and indexes stay) | — (no collection's code names another, and Chroma has no foreign keys) | — | a metadata key isn't renamed (every record keeps its own keys) and neither is a database (its only property is its name); the error says what to do instead |
| Pinecone | yes (namespaces only) | a namespace, through an alias (`POST /indexes/<index>/namespace-aliases`, API 2026-07) made in every index: the old name keeps working and the tree lists the alias as a database of its own | — | — | indexes aren't renamed (Pinecone has no API for it) and neither are metadata fields |
| LanceDB | yes | columns, with `ALTER TABLE … RENAME COLUMN`, everywhere; tables, with `ALTER TABLE … RENAME TO`, only on LanceDB Cloud and Enterprise | — (nothing names a table or a column in code: there are no views, routines or foreign keys) | — | in a folder or a bucket LanceDB rejects the table rename (the console says so and how to copy the table instead); LanceDB has no index rename: drop the index and make it again |
| Faiss | yes | an index (`rename docs {"to": "new"}`); not columns | — (nothing names an index in code) | — | — |
| Milvus | yes | collection (`collections/rename`, in its database or into another one with `<db>.<name>`) and alias (the new one is made for the same collection and then the old one dropped, so both answer meanwhile) | a collection's aliases follow it in the same database | — | into another database Milvus asks to drop the collection's aliases first; fields, indexes and databases aren't renamed (refused, saying what to do instead) |
| Ahnlich, Ahnlich AI | no | — | — | — | the protocol has no rename call: clone the store with the new name and drop the original |
| HelixDB | not offered | — | — | — | a label is fixed when its elements are created and no operation changes it: to rename one, create elements with the new label and delete the originals |
| Weaviate | yes (aliases only; Weaviate 1.32 or later) | alias (the new alias is made on the same collection and then the old one is dropped: both names work in between, so no client finds nothing) | — | — | collections aren't renamed and neither are properties (Weaviate's API has no call for either; the error suggests an alias for a collection) |
| Snowflake | yes (no live test) | tables, views, materialized views, sequences (`ALTER … RENAME TO`), functions and procedures (`ALTER FUNCTION\|PROCEDURE f(types) RENAME TO`, each overload), columns (`ALTER TABLE … RENAME COLUMN`), schemas (`ALTER SCHEMA … RENAME TO`) | foreign keys | — (nothing is re-created: views, materialized views, functions, procedures, tasks, streams and dynamic tables that name the object are only listed, to fix by hand; re-creating them would hand them to the renaming role and lose their security settings, the schedule of tasks, the offset of streams and the rows of materialized and dynamic tables) | no indexes or constraints; databases: see [Renaming a database](#renaming-a-database); DDL is committed statement by statement |
| BigQuery | yes (no live test) | tables (`ALTER TABLE … RENAME TO`), columns (`ALTER TABLE … RENAME COLUMN`) | — | `CREATE OR REPLACE` | no views, routines or datasets; it does not rename partition, clustering or key columns or STRUCT fields; search and vector indexes are lost; it cannot be done with streaming active; references written as `project.dataset.table` inside a single pair of backticks are not detected |
| Databricks | yes (no live test) | tables (`ALTER TABLE … RENAME TO`), views (`ALTER VIEW … RENAME TO`), columns (`ALTER TABLE … RENAME COLUMN`, with column mapping) | — | `CREATE OR REPLACE` | columns only in Delta tables with `delta.columnMapping.mode` = `name` or `id`; no schemas, functions or materialized views; with AWS Glue as metastore there is no `RENAME` |
| Trino, Starburst | yes | tables, views and materialized views (`ALTER TABLE\|VIEW\|MATERIALIZED VIEW … RENAME TO`), columns (`ALTER TABLE … RENAME COLUMN`) and schemas (`ALTER SCHEMA … RENAME TO`) | — | — (views, materialized views and SQL functions that name the object are only listed, to fix by hand: re-creating them would make the renaming user their owner and lose the security settings they had); the script starts with a `USE` of the object's schema | what is accepted is decided by the connector (memory and Iceberg rename everything; Hive does not rename some things); names are stored in lowercase, so uppercase is rejected; it is not transactional; when renaming a schema, views inside that name tables unqualified stop working (a warning is given) |
| Presto | yes | tables (`ALTER TABLE … RENAME TO`), views (`ALTER VIEW … RENAME TO`), columns (`RENAME COLUMN`) and schemas (`ALTER SCHEMA … RENAME TO`) | — | — (views and SQL functions that name the object are only listed, to fix by hand, for the same reason as Trino); the script starts with a `USE` of the schema | no materialized views; the memory connector does not rename columns or schemas, and old versions have no `ALTER VIEW … RENAME`; the rest, same as Trino |
| Amazon Athena | yes (no live test) | Iceberg tables (`ALTER TABLE … RENAME TO`), Iceberg table columns (`ALTER TABLE … CHANGE COLUMN`) and views (created with the new name and the old one dropped) | — | `CREATE OR REPLACE VIEW` | external (Hive) tables are not renamed: the server rejects the table and DBine rejects its columns, because in Parquet or ORC they would stop reading data; names only `[a-z0-9_]`; the renamed view loses its Lake Formation permissions; a column is renamed only if the catalog's type for it fits a strict type grammar (primitives, `decimal`, `char`, `varchar`, `array`, `map` and `struct`, with no quotes, `;`, comments or line breaks), otherwise the rename is refused; it is not transactional |
| Dremio | yes | Iceberg table columns (`ALTER TABLE … CHANGE COLUMN`) and views (created with the new name and the old one dropped) | — | `CREATE OR REPLACE VIEW` | it has no `RENAME`: tables, spaces and folders are not renamed; composite-type columns, no; the renamed view loses reflections, wiki, tags and permissions; dependents are only searched in the same space or source and its folders; a view or column type whose stored text would split into several statements (a `;` outside strings and comments; `//` is read as a comment, as the server does) is refused |
| Apache Drill | yes | views (created with the new name and the old one dropped) | — | `CREATE OR REPLACE VIEW` | tables (files), columns and workspaces are not renamed; a view whose stored text would split into several statements (a `;` outside strings and comments; `//` is read as a comment, as the server does) is refused |
| Apache Arrow Flight SQL | no | — | — | — | generic protocol: the DDL depends on the backend and there is no portable one |
| Google Cloud Spanner | yes | tables (`ALTER TABLE … RENAME TO`) and views (created with the new name and the old one dropped) | indexes, foreign keys, interleaved tables and change streams | dropped before the change and created again after (Spanner does not rename a table used by a view); views that read a dropped view, in a chain, are dropped before and created again unchanged | it does not rename columns, indexes, sequences, constraints or schemas; it is not atomic; foreign keys were not tested live (the emulator does not rename tables with foreign keys) |
| SAP HANA | yes (no live test) | table, column, index (`RENAME TABLE s.t TO n`, `RENAME COLUMN s.t.c TO n`, `RENAME INDEX s.ix TO n`) | indexes and foreign keys (to verify) | `CREATE OR REPLACE` (views, procedures, functions) | no views, routines, constraints or schemas; DDL without a transaction; in versions without `CREATE OR REPLACE` that step fails |
| Firebird | yes | column (`ALTER TABLE t ALTER COLUMN a TO b`) | ordinary indexes | dropped before and created after with `CREATE OR ALTER`; no transaction (the drop only takes effect on commit) | it rejects if the column is in a view, routine, trigger, CHECK or primary/unique/foreign key; triggers with `NEW.column` stay manual |
| ODBC: Db2 (LUW) | yes (no live test) | table, column, index (`RENAME TABLE\|INDEX`, `ALTER TABLE … RENAME COLUMN`) | indexes | `CREATE OR REPLACE`; in a transaction | it rejects tables with triggers or in foreign keys |
| ODBC: Db2 for z/OS | yes (no live test) | table, column, index (`RENAME TABLE\|INDEX`, `ALTER TABLE … RENAME COLUMN`) | indexes | drop and create | it rejects tables with triggers or read by views that are not rewritten |
| ODBC: Db2 for i | yes (no live test) | table, view, index (`RENAME TABLE\|INDEX`) | — | drop and create | no columns |
| ODBC: Sybase ASE | yes (no live test) | table, view, column, index (`sp_rename`) | keys and indexes | drop and create | only objects of the connected user |
| ODBC: Informix | yes (no live test) | table, column, index (`RENAME TABLE\|COLUMN\|INDEX`) | views | drop and create (triggers and SPL) | — |
| ODBC: Teradata | yes (no live test) | table, view (`RENAME TABLE\|VIEW db.x TO db.n`) | — | drop and create | no columns |
| ODBC: Vertica | yes (no live test) | table, view, column, schema (`ALTER TABLE\|VIEW\|SCHEMA … RENAME TO`, `RENAME COLUMN`) | — | `CREATE OR REPLACE` | DDL without a transaction |
| ODBC: Exasol | yes (no live test) | table, view, column, schema (`RENAME TABLE\|VIEW\|SCHEMA`, `ALTER TABLE … RENAME COLUMN`) | — | `CREATE OR REPLACE` | — |
| ODBC: rest of the presets | no | — | — | — | unconfirmed syntax |
| Apache Phoenix | no | — | — | — | Phoenix has no `RENAME` of tables or columns |
| ksqlDB | no | — | — | — | it does not rename streams, tables or columns (`ALTER STREAM/TABLE` only adds columns) |
| Redis, Valkey, Dragonfly | yes | keys (`RENAMENX` inside an `EVAL`: if the new key already exists, it fails without overwriting it) | — | — (the server stores nothing that names a key) | it keeps value and TTL; in Redis Cluster both keys have to fall in the same hash slot (a warning is given if not; use the same `{…}` tag) |
| etcd | no | — | — | — | the scripting language (etcdctl) has no `txn`: there is no atomic way to put the new key and delete the old one without overwriting an existing one |
| Amazon DynamoDB | no | — | — | — | the service does not rename tables |
| InfluxDB (v1, v2, v3) | no | — | — | — | InfluxQL does not rename databases, retention policies or measurements; in v2 the API renames a bucket, but the session script is Flux and cannot express it; InfluxDB 3 Core does not rename databases or tables |
| Apache IoTDB, TimechoDB | no | — | — | — | the tree model does not rename series, devices or databases (`ALTER TIMESERIES … RENAME` only changes tag keys); 2.x's table model rejects renaming tables and columns |
| KDB+ | yes | tables in memory (copied to the new name, then the old one deleted: `![`.;();0b;enlist `t]`) and their columns (`xcol`), after checking on the server that the new name is free | — | they are listed, not rewritten (q functions and views) | partitioned and splayed tables; views, functions and variables; not atomic |
| TDengine | yes | ordinary table columns (`ALTER TABLE … RENAME COLUMN a b`, the timestamp one included) and supertable tags (`ALTER STABLE … RENAME TAG a b`) | the tag's index | streams that use the name are dropped before and created again after, rewritten, over the same output table (a tag used by a stream goes the same way) | it does not rename tables, supertables, supertable columns, subtables, views, streams, topics or databases; the server rejects a column or tag used by a topic; what arrives while the stream is dropped is not processed |
| OrientDB | yes | vertex, edge and document classes (`ALTER CLASS … NAME`, `UNSAFE` on edges) and properties (`ALTER PROPERTY … NAME` + `UPDATE … SET new = old REMOVE old`) | — | they are listed, not rewritten (functions) | their indexes are dropped and recreated (they keep the name), read from the class structure; on edges the vertices' `out_`/`in_` fields are moved; it is not atomic; it does not rename indexes, functions or sequences, nor V/E, `out`/`in`, or `@` attributes |
| Neo4j, Memgraph, Amazon Neptune | not offered | — | — | — | A label or relationship type is not renamed: changing it is `SET n:New REMOVE n:Old` on every node (or recreating each relationship), which rewrites the data, can take hours on a large graph, is not atomic outside a transaction the size of the graph and forces recreating the label's indexes and constraints. Queries saved outside the database are not seen either. |
| Power BI | yes (the model only) | the semantic model's own name (`RENAME MODEL`, through Fabric's Update Semantic Model); nothing inside it | — | — | public cloud only; not for models of **Mi área de trabajo**; needs write permission on the model; reports follow the model by id, XMLA and Excel connections that name it stop finding it; objects inside a model (tables, columns, measures) aren't renamed because DBine doesn't write a model's definition |

### Renaming a database

**Rename…** on a database node is offered in SQL Server (also Azure SQL
Database and Babelfish), the PostgreSQL family (PostgreSQL, Aurora, AlloyDB,
Cloud SQL, Timescale, YugabyteDB, Greenplum, Cloudberry, Greengage, EDB,
KingbaseES, Fujitsu, openGauss, CockroachDB, RisingWave, Redshift,
Yellowbrick), MySQL, MariaDB, Aurora MySQL, Cloud SQL for MySQL, Snowflake,
MongoDB and Power BI (a semantic model). Details of each are in [`rename.md`](rename.md#renaming-a-database).

Tested against real servers: SQL Server, Babelfish, PostgreSQL, CockroachDB,
MySQL, MariaDB and MongoDB (SQL Server, PostgreSQL and CockroachDB
included the sessions-open case). YugabyteDB, openGauss, Greengage and
RisingWave were checked by hand. Azure SQL Database, Redshift, Yellowbrick,
Snowflake (unit tests only) and the rest follow the vendor's documentation.

| Engine | What is missing | Reason |
|---|---|---|
| Microsoft Fabric | Rename a warehouse | Warehouses are renamed in the Fabric portal, not from T-SQL |
| SQL Server, Azure SQL, Babelfish | System databases | Refused on purpose |
| Materialize | Rename a database | Its `ALTER DATABASE` has no `RENAME` |
| CrateDB | Rename a database | Its databases are schemas; schemas are renamed from their own node |
| H2 | Rename a database | One database per file and no SQL to rename it: rename the file and edit the connection |
| Denodo | Rename a database | It changes nothing through SQL; databases are managed in Denodo |
| TiDB | Rename a database | `RENAME TABLE` across databases leaves the foreign keys pointing at the old database, so they would break when it is dropped |
| SingleStore, StarRocks, Apache Doris, VeloDB, Databend, GreptimeDB | Rename a database | A table can't be moved to another database with a rename, so the emulation used for MySQL isn't possible |
| Manticore Search | Rename a database | One namespace: there are no databases |
| OceanBase | Rename a database | Pending: the MySQL emulation was not verified against it |
| FerretDB, Amazon DocumentDB | Rename a database | Pending: `renameCollection` across databases was not verified on them |
| SQLite, DuckDB, libSQL / Turso | Rename a database | The file is the database and the connection: rename the file and edit the connection |
| Oracle | Rename a database | Changing the name of a database is an offline DBA operation (`nid`), not SQL |
| BigQuery | Rename a dataset | The driver has no rename for datasets (its rename spec does not offer databases) |
| Cassandra, ScyllaDB | Rename a keyspace | The driver's rename spec does not offer keyspaces |
| Redis, Valkey, Dragonfly | Rename a database | Databases are numbered, they have no name |
| InfluxDB, Neo4j, CouchDB, Firebird, SAP HANA, Databricks (catalogs), Elasticsearch, Amazon DynamoDB and the rest | Rename a database | Their rename spec does not offer database renaming: the engine or its client has no rename for it, or the "database" is another concept (an index, a table, a file) |

## Approximate rows and comments

[Document the database](database-docs.md) shows, below each table,
**Rows (approximate)**, and the comments of views, routines, triggers,
sequences and types. They are fetched by `Session::row_estimates` and
`Session::object_comments` (`crates/dbine-driver/src/stats.rs`); by default
they return empty. Rows come **only from statistics the engine already
keeps**, never from a `COUNT`: it neither scans nor locks. The number may be
out of date until the engine refreshes its statistics. A table without
statistics is left without a figure.

All drivers implement it except Spanner, IoTDB, ksqlDB and InfluxDB 1/2
(their reasons are in the table).

**Tested against real servers:** PostgreSQL 16 and CockroachDB; SQL Server
2022 (including the generic ODBC preset over ODBC Driver 18); Oracle 23;
Firebird; MySQL and MariaDB; ClickHouse and Timeplus; BigQuery (emulator);
Trino (`memory` connector); Dremio, Drill, DSQL (as plain PostgreSQL), Flight
SQL (GizmoSQL) and Phoenix; SQLite and DuckDB (files); libSQL, TDengine and
InfluxDB 3; MongoDB, FerretDB, CouchDB, Elasticsearch, Qdrant, Chroma, Milvus, Ahnlich, Ahnlich AI and Redis. **Everything
else only has unit tests** and follows the vendor's documentation.

| Driver | Rows (source) | Comments (source) |
|---|---|---|
| `postgres` (PostgreSQL and family) | `pg_class.reltuples` of tables, partitioned tables and materialized views (without `ANALYZE`: -1, or 0 with no pages before PG 14, and it is omitted) | `obj_description` of views, materialized views, sequences, functions, procedures, triggers and types |
| `helixdb` | the count of each label, from one read that groups by `$label` | — |
| `postgres`: CockroachDB | `estimated_row_count` from `SHOW TABLES` (table statistics; `reltuples` is always null); 0 only if `SHOW STATISTICS` has the table | like PostgreSQL |
| `postgres`: Redshift | `svv_table_info.tbl_rows`, then `pg_class` | like PostgreSQL |
| `postgres`: Yellowbrick | counters from `sys.table`, then `pg_class` | like PostgreSQL |
| `postgres`: CrateDB | documents of the primary shards (`sys.shards`) | none: CrateDB does not store comments |
| `postgres`: RisingWave | keys of each table's and materialized view's state (`rw_catalog.rw_table_stats`) | like PostgreSQL |
| `postgres`: H2 | `information_schema.tables.row_count_estimate` | `REMARKS` |
| `postgres`: Materialize | none: it stores sizes, not rows | `mz_internal.mz_comments` |
| `postgres`: Denodo | none: its views read the sources live | views' description |
| `dsql` | `pg_class.reltuples` (DSQL runs `ANALYZE` by itself; -1 is omitted) | `obj_description` of views, sequences and functions; what DSQL refuses to read is skipped |
| `mysql` (MySQL, MariaDB, TiDB, OceanBase, StarRocks, Doris…) | `information_schema.TABLES.TABLE_ROWS`, the storage engine's estimate (in StarRocks and Doris, the tablet reports); Databend: `system.tables.num_rows`; Manticore: `SHOW TABLE … STATUS` (`indexed_documents`), one table at a time | `ROUTINE_COMMENT` of procedures and functions; `TABLE_COMMENT` of MariaDB sequences and of views (and StarRocks materialized views) when the engine stores one. Triggers have no comments |
| `sqlserver` (and Azure SQL, Fabric) | `sys.dm_db_partition_stats` (needs `VIEW DATABASE STATE`); without that permission, `sys.partitions.rows` | `MS_Description` extended property of views, procedures, functions, triggers, sequences, synonyms and types. Fabric has no extended properties |
| `oracle` | `ALL_TABLES.NUM_ROWS` (`DBMS_STATS` statistics; NULL is omitted); materialized views under the view's name | `ALL_TAB_COMMENTS` (views) and `ALL_MVIEW_COMMENTS`; Oracle does not store comments for PL/SQL units, sequences or synonyms |
| `hana` | `M_TABLES.RECORD_COUNT`; without access, `M_CS_TABLES.RECORD_COUNT` (columnar tables only) | `SYS.VIEWS.COMMENTS` (views); HANA does not store comments for procedures, functions, triggers or sequences |
| `firebird` | Firebird does not store a count: it is estimated as `1 / selectivity` of the unique index statistic (`RDB$INDICES.RDB$STATISTICS`), preferring the primary key. Without a unique index, or with a statistic never computed (0), it is omitted. It is updated with `SET STATISTICS` | `RDB$DESCRIPTION` of views, procedures, functions, packages, triggers, sequences and domains |
| `odbc`: Db2 (LUW) | `SYSCAT.TABLES.CARD` (`RUNSTATS`; -1 = never) | `REMARKS` |
| `odbc`: Db2 for z/OS | `SYSIBM.SYSTABLES.CARDF` (`RUNSTATS`) | `REMARKS` |
| `odbc`: Db2 for i | `QSYS2.SYSTABLESTAT.NUMBER_ROWS` | `LONG_COMMENT` |
| `odbc`: Sybase ASE | `row_count()` (`systabstats`) | tables and columns only |
| `odbc`: SQL Anywhere | `SYS.SYSTAB.count` (updated at each checkpoint) | `remarks` |
| `odbc`: Informix, GBase 8s | `systables.nrows` of the tables `UPDATE STATISTICS` saw | tables and columns only |
| `odbc`: Teradata | `DBC.StatsV.RowCount` (`COLLECT STATISTICS`) | `CommentString` |
| `odbc`: Vertica | `v_monitor.projection_storage.row_count`, the largest projection | `v_catalog.comments` |
| `odbc`: Exasol | `EXA_ALL_TABLES.TABLE_ROW_COUNT` | `*_COMMENT` columns |
| `odbc`: Netezza | `_V_TABLE.RELTUPLES` | `DESCRIPTION` |
| `odbc`: Dameng | `ALL_TABLES.NUM_ROWS` (`DBMS_STATS`) | `ALL_TAB_COMMENTS` |
| `odbc`: MonetDB | `sys.tablestorage.rowcount` | `sys.comments` |
| `odbc`: Ingres | `iitables.num_rows` | tables and columns only |
| `odbc`: SQream | `sqream_catalog.tables.row_count` | none |
| `odbc`: SQL Server (generic preset) | `sys.partitions.rows` | `MS_Description` |
| `odbc`: Hive, Impala, Spark, Kyuubi, Cloudera | none: statistics are in the metastore and require a `DESCRIBE`/`SHOW TABLE STATS` call per table. Explicit pending item: owner's decision | none |
| `odbc`: MaxDB | none: it could not be confirmed that `SYSINFO.TABLESIZE` does not scan data, so it is excluded by the no-scan rule | none |
| `odbc`: IRIS, Caché, OpenEdge, Mimer and the minor presets | none: no reliable catalog source is known | none |
| `sqlite`, `libsql` | `sqlite_stat1`, only if it exists (created by `ANALYZE`); without that table there is no statistic and the answer is empty. `ANALYZE` is never run, because it writes to the file | none: SQLite has no comments on objects |
| `duckdb` | `duckdb_tables().estimated_size` (storage metadata); tables of attached catalogs from other engines do not have it | `COMMENT ON` of views, macros, sequences and types |
| `clickhouse` (and Timeplus Proton) | `system.tables.total_rows`; NULL (Log, external tables, views) is omitted | `COMMENT` of views, materialized views and dictionaries |
| `trino` (and Presto) | `SHOW STATS FOR` per table, `row_count` of the summary row: it asks the connector for the statistics it stores (Hive metastore, Iceberg snapshot summary, Delta log…). At most `MAX_TABLES` tables; without connector statistics it is omitted | `system.metadata.table_comments` (views) and `system.metadata.materialized_views`; Trino has no function comments |
| `athena` | `numRows` (Hive/Spark `ANALYZE`) or `recordCount` (Glue crawler) in the catalog table's parameters, with `ListTableMetadata`: free, does not bill or read S3. Athena's `ANALYZE` only stores column statistics | the views' `comment` parameter; Athena writes "Presto View" there (discarded) and has no `COMMENT` for views, so only those created from Hive or Spark come out |
| `bigquery` | `numRows` from `tables.get` (REST, no query job, no cost) for tables, snapshots, clones and materialized views; views and external tables do not have it | `description` of views, materialized views, functions and procedures. Each object is read separately, up to `MAX_OBJECTS` |
| `databricks` | `spark.sql.statistics.numRows` property through Unity Catalog's REST API (it wakes no warehouse); left by `ANALYZE TABLE … COMPUTE STATISTICS` or predictive optimization. Without `ANALYZE`, it is omitted. The `hive_metastore` catalog is not in the API: empty | `comment` of views, materialized views and functions |
| `snowflake` | `rows` column of `SHOW TABLES` and `SHOW MATERIALIZED VIEWS` (micro-partition metadata; no warehouse, no billing). External tables do not have it | views, materialized views, functions, procedures, sequences, streams and tasks; the fixed `description` text when there is no comment is discarded |
| `dremio` | none: neither `INFORMATION_SCHEMA` nor the catalog API bring counts, and counting would run a job that reads the source | views' description (wiki) through the catalog API, up to `MAX_VIEWS`; no jobs |
| `drill` | `NUM_ROWS` of `INFORMATION_SCHEMA.TABLES`, which comes from Drill's metastore once `ANALYZE TABLE … REFRESH METADATA` has run; without a metastore it is NULL and omitted; before Drill 1.17 the column does not exist | none: Drill has no `COMMENT` |
| `flightsql` | only if the server is DuckDB (GizmoSQL): `duckdb_tables().estimated_size`; Dremio, DataFusion and others: none, because Flight SQL's metadata commands (`GetTables`) bring no counts | only with DuckDB (GizmoSQL): `comment` of `duckdb_views()`; Flight SQL does not list functions or sequences |
| `phoenix` | `SYSTEM.STATS` (guide posts from `UPDATE STATISTICS` and major compactions), sum of `GUIDE_POSTS_ROW_COUNT`; it falls short by the rows after the last guide post (300 MB by default); a small table or one without statistics is omitted; views share storage and have none. Generic Avatica: empty | none: Phoenix has no `COMMENT` |
| `cassandra` (and ScyllaDB) | the node's partition estimates (`system.table_estimates` in Cassandra 4.0+, `system.size_estimates` before and in ScyllaDB), extrapolated to the ring by the fraction of ranges the node covers. **They count partitions, not CQL rows**: a table with clustering columns has more rows. Amazon Keyspaces has neither table: none | `comment` of tables (comes with the schema) and materialized views (`system_schema.views`); types and functions have none |
| `influxdb`: v3 | rows of the Parquet files already persisted (`system.parquet_files`), without reading data; **points still in the WAL (the last few minutes) do not add up yet**; a token without access to the system tables gets nothing | none: InfluxDB has no comments |
| `influxdb`: v1 and v2 | none: the engine stores no row statistics | none: Flux and InfluxQL have no comments |
| `tdengine` | none: `SHOW TABLE DISTRIBUTED` would give them without reading data, but it costs more the more tables grow and is left out by the rule of not loading the server. Explicit pending item: owner's decision | `ins_tables.table_comment` of subtables (tables and supertables already bring theirs); views, streams and topics have none |
| `mongodb` (and FerretDB, DocumentDB) | `estimatedDocumentCount` per collection (metadata, no scan); views and collections the user cannot count are omitted | none: MongoDB stores no comments on collections, views or indexes |
| `cosmosdb` | `documentsCount` from `x-ms-resource-usage` (with `x-ms-populatequotainfo`); the service updates it every few minutes; -1 while it does not know. A `COUNT` would read all items and cost RUs | none |
| `couchbase` | `kv_collection_item_count` gauge per collection, from the statistics REST API (`/pools/default/stats/range`, Couchbase Server 7.0+), summed across nodes; earlier versions or without the privilege: none | none: it stores no comments |
| `couchdb` | `doc_count` from `GET /{db}` for `_all_docs`; views only report the index size | none |
| `dynamodb` | `ItemCount` from `DescribeTable`, of the table and its secondary indexes; the service refreshes it about every six hours, so it lags behind recent writes. A `Scan` with `COUNT` would read and bill the whole table | none: tags are not comments |
| `elasticsearch` (and OpenSearch, Open Distro) | `docs.count` from `_cat/indices` (primary documents; it also counts nested ones); a data stream adds up its backing indexes; closed indexes and aliases are omitted | none |
| `solr` | `index.numDocs` from `admin/cores?action=STATUS`. In SolrCloud the collection is only reported if all its shards have a replica on the node DBine connects to | none |
| `qdrant` | `points_count` of each collection (the server's own count, approximate, no scan); a collection dropped while reading is skipped | none: aliases have no comments, and a collection's `metadata` belongs to its definition |
| `chroma` | the count of each collection | none: a collection has no comment, and its `metadata` belongs to its definition |
| `pinecone` | the records of each index in the tab's namespace (`describe_index_stats`); an index that isn't ready is skipped | none: an index has no comments |
| `lancedb` | the live rows of each table, from its manifest (no scan) | none: LanceDB tables carry no comments |
| `faiss` | the vectors of each index (`ntotal`), read from the file | none: an index has no comment |
| `milvus` | `rowCount` of each collection (`collections/get_stats`, Milvus's own count, no scan); a collection dropped while reading is skipped | none: a collection's description is its table's comment, which the schema already brings |
| `ahnlich`, `ahnlich-ai` | each store's entries (`len` in `LISTSTORES`) | none: Ahnlich keeps no comments on its stores |
| `weaviate` | one `Aggregate` count for the collections (the shards' counts for those with tenants) | none: the descriptions of collections and properties come with the schema |
| `orientdb` | `records` of each class in the database metadata (`GET /database/{db}`); it is polymorphic: it includes the subclasses' records | classes and their properties already bring their description with the schema; functions, sequences and indexes have none |
| `neo4j` | nodes per label and relationships per type, from the count store (only the two exact forms of `count` that the planner answers without touching data). Memgraph: `count` of `SHOW INDEX INFO` on label-only or type-only indexes; a label without an index has no figure. Neptune: none, because its statistics summary gives graph totals and names, not a count per label | none: Neo4j, Memgraph and Neptune store no comments |
| `redis` (and Valkey, Dragonfly) | number of keys in the logical database (`keys=` of `INFO keyspace`), **per database and not per collection**: it does not appear under any table in the document | none |
| `etcd` | `etcd_debugging_mvcc_keys_total` gauge from `/metrics`, of the **whole keyspace** (etcd keeps no count per prefix): it does not appear under any table in the document; a connection limited to a prefix, or without access to `/metrics`, gets nothing | none |
| `spanner` | none: it stores no row counts (`SPANNER_SYS` only reports sizes in bytes) | none: GoogleSQL has no `COMMENT` |
| `powerbi` | `INFO.STORAGETABLES` row counts for a model admin on capacity; otherwise the `RowNumber` cardinality that `COLUMNSTATISTICS()` reports (statistics the engine keeps, no scan) | `description` of measures, hierarchies, calculation groups, roles, perspectives and functions |
| `iotdb` | none: the schema stores no counts per device, and counting would be a `SELECT COUNT(*)` over the TsFiles, which the no-scan rule forbids | none: it has no comments |
| `ksqldb` | none: it exposes no message count per stream or table | none: it has no comments |

**Explicit pending item:** TDengine (rows) and Hive, Impala, Spark, Kyuubi and
Cloudera through ODBC (rows) await the owner's decision.

## Modify tables (designer in edit mode)

**Modify…** opens the designer with the table as it is, and builds a single
script with the engine's `ALTER` (the same one as **Compare schemas**, `Driver::sync_script`).
How to use it: [`schema-compare.md`](schema-compare.md#modify-a-table).
The explorer offers it when the driver has a designer (`designer`), answers
`supports_schema_sync`, the object's type is the designer's (table, collection,
index, stream…) and the connection is not read-only.

All engines that meet those two conditions have it, that is, those in
this document's "Sync" tables that also have a designer.
What can change in each one is what those tables say: what the engine does not
apply with DDL is left as a warning in the script and is not run (for example,
a column's type in Cassandra, or the fields of documents that already exist in
MongoDB).

**Tested against real servers:** SQL Server, PostgreSQL, CockroachDB,
MySQL, MariaDB, SQLite, Oracle, ClickHouse, Cassandra and MongoDB. **Everything
else only has unit tests** and follows the vendor's documentation.

Renaming a column inside the designer goes through **Rename…**
([`rename.md`](rename.md)). In engines whose `rename_spec` does not cover
columns, an existing column's name is fixed in the designer and the reason is
shown (see "Rename with impact"). The table's name and schema are not changed
here: that is **Rename…**.

| Engine | What is missing | Reason |
|---|---|---|
| Denodo | Modify… | It is a virtual layer: it has no designer (`designer` returns `None`) or table DDL; views are defined in Denodo. |
| Apache Calcite Avatica (Phoenix in generic mode) | Modify… | No designer or sync: the DDL depends on the database behind the server and the driver does not know which one it is. |
| Amazon Neptune | Modify… | No designer or sync: it has no user-defined schema, indexes everything by itself and has no constraints. |
| NetSuite (ODBC) | Modify… | SuiteAnalytics Connect is read-only: it has no designer or sync. |
| InfluxDB (v1, v2, v3) | Modify… | No designer or DDL: measurements and their fields are created when data is written. |
| Apache Drill | Modify… | No designer or sync: its tables are files created with `CREATE TABLE AS`, with no columns to modify. |
| Apache Arrow Flight SQL | Modify… | It is a protocol, not an engine: the DDL depends on the backend and there is no portable one. Connect with the database's own driver. |
| Power BI | Modify… | A model has no designer and no sync: DBine reads its definition and never writes it (see [Power BI](#power-bi-semantic-models)). Compare schemas still works, compare only. |
| CouchDB | Modify… | It has sync (indexes and design docs), but no designer: documents have no schema, so there is no table to open. |
| Redis, Valkey, Dragonfly | Modify… | They have a key designer, but keys have no schema to alter. Their search indexes are synced from Compare schemas. |
| etcd | Modify… | It has a key designer, but no sync: it has no schema, only keys with values. |
| Cosmos DB | Changing an existing container | The sync only creates and drops containers: the partition key, unique keys, index policy, TTL and RU/s are changed from the portal or the Azure CLI, not with SQL. The script warns and does not run. |
| Cassandra, ScyllaDB, Keyspaces | Changing a column's type or the primary key | The engine has no `ALTER` for that: the table has to be recreated. The script warns and does not run. |
| MongoDB, FerretDB, DocumentDB | Changing the fields of documents that already exist | Documents have no columns: they are modified by rewriting each one. The validator, indexes and options are changed; fields are left as a warning. |
| Elasticsearch, OpenSearch | Changing the type or dropping a field, changing shards | The mapping is not modified in place: reindexing is needed. The script warns. |
| Qdrant | Adding or removing a vector, changing a vector's size, distance, datatype or multivector setting, shards, sharding method and WAL | Qdrant 1.20 rejects or silently ignores them in `PATCH /collections/<name>`: the collection has to be created again and its points loaded again. The script warns and doesn't run them. |
| Chroma | Changing a collection's space, algorithm, `ef_construction`, embedding size or a key's index | Chroma sets its index and schema when it makes the collection, and `PUT /collections/<name>` takes only its metadata, its embedding function and a few index parameters. The collection has to be created again and its records copied: the script warns and doesn't run them. Chroma can't leave a collection without metadata either. |
| Pinecone | Changing the dimension, metric, vector type or where an index runs in an index that exists | Pinecone's `PATCH /indexes/<name>` takes only deletion protection, tags, replicas, pod type, read capacity and the hosted model: the index has to be created again (see "What is not compared"). |
| LanceDB | A new NOT NULL column, a column that becomes NOT NULL, and changing or removing the primary key once set | Lance adds columns as nulls, can't stop one that exists from accepting nulls, and keeps one unenforced single-column key per table that it doesn't change. The script warns and doesn't run them. A table is renamed only on LanceDB Cloud and Enterprise. |
| Milvus | Changing a field's type, dimension or element, the primary key, the partition or clustering key, nullability, default or analyzer, shards, partitions, consistency and functions; dropping a field on Milvus 2.x | Milvus's REST API has no request that changes them, and `collections/fields/drop` arrived in 3.0. The script warns and doesn't run them: see [Compare schemas](#compare-schemas). |
| Ahnlich | Changing a store's dimension | The dimension is fixed when the store is made: the script warns and doesn't run it. Copy the entries into a new store. |
| Ahnlich AI | Changing a store's models or `STOREORIGINAL` | Both are fixed when the store is made: the script warns and doesn't run it. Copy the entries into a new store. Predicate and algorithm indexes do change in place. |
| HelixDB | Renaming a label; disabling an index | A label is fixed at creation and no operation changes it. An index is created, dropped, or its build retried or aborted; an active one can't be turned off. |
| Weaviate | Changing a property's type, tokenization or nested properties, turning an index on, removing a property or a vector, and changing a vector's index type, distance, `maxConnections`, `efConstruction` or vectorizer, multi-tenancy or the shards | Weaviate rejects them in `PUT /v1/schema/<Collection>`: they are fixed when the collection or the property is made. The script drops the collection and creates it again, with a warning that its objects are lost. |
| Explicit pending item | Modify… in the engines where it was not tested | Only the ten engines above were tested against a server. The rest still have to be tested: there are no containers or emulators for all of them. |

## Notebook write cells

A notebook's write cell writes a DataFrame into a table
([notebooks.md](notebooks.md#writing-a-dataframe-to-a-table)) through
`Session::write_rows` (`dbine_driver::write`) and the modes in
`Driver::write_modes`. SQL engines share one path: a bulk load into a
staging table, then set-based statements in one transaction. An engine
without modes still takes **Insert** through its bulk load, without a
transaction. Values never go into statement text, so engines without a bulk
load don't write from a notebook at all (their `insert_script` writes values
as literals).

**Tested against real servers** (`dbine-test-*` containers): SQL Server 2022
(every mode, also with an identity key, and a new table), PostgreSQL 16
(every mode and a new table), MySQL 8, Oracle 23 (every mode; no staging
table left behind) and MongoDB (every mode). SQLite and DuckDB files, every
mode, in the unit tests.

| Engine | Modes | One transaction | How |
|---|---|---|---|
| SQL Server, Azure SQL | all four | yes | `INSERT BULK` into a `#temp` table; `UPDATE … FROM … JOIN`; `IDENTITY_INSERT` around the inserts when an identity column is written |
| PostgreSQL and the variants with `COPY` (TimescaleDB, YugabyteDB, openGauss, KingbaseES, AlloyDB, Aurora, Greenplum, Cloudberry, Greengage…) | all four | yes (not on Materialize, RisingWave, CrateDB or Denodo, which have no `COPY` either) | `COPY` into a `TEMPORARY` table; `UPDATE … FROM` |
| MySQL, MariaDB, TiDB, Aurora MySQL, Cloud SQL MySQL | all four | yes | `LOAD DATA LOCAL` (or prepared inserts) into a `TEMPORARY` table; `UPDATE … JOIN`. "Updated" counts the rows whose key matched |
| Oracle, Oracle Autonomous | all four | yes | array DML into a global temporary table in the user's schema (needs `CREATE TABLE`), dropped afterwards; `MERGE … WHEN MATCHED` for the update |
| SQLite | all four | yes | `TEMP` table; `UPDATE … FROM` (SQLite 3.33+) |
| libSQL / Turso | all four | with Hrana 3 | as SQLite, over its HTTP stream (not tested live) |
| DuckDB | all four | yes | appender into a table next to the target, dropped afterwards; `UPDATE … FROM` |
| MongoDB, FerretDB, DocumentDB | all four | no | `insertMany`; `update` commands by key (`$set`, `upsert: true`); replace is `deleteMany({})` then the insert. What was written before a failure stays (the result says how much) |
| Qdrant | all four | no | by point id (`id` is the key): Insert upserts after checking none of the batch's ids exists; Update sets the given payload keys and vectors of points that exist; Upsert does both; Replace deletes every point and loads. What was written before a failure stays |
| Chroma | all four | no | by record id (`id` is the key): Insert adds after checking none of the batch's ids exists; Update changes the given fields of records that exist (a null metadata value removes the key; a null document, uri or embedding leaves it as it was, because Chroma can't remove those); Upsert does both; Replace deletes every record and loads. Every row needs its embedding. What was written before a failure stays |
| Pinecone | all four | no | by record id: Insert, Update, Upsert and Replace as in a transfer, in upserts of 1,000 records or 1.8 MB (96 when the index embeds text). What was written before a failure stays |
| LanceDB | all four | yes (Replace: no) | `add`, and `merge_insert` by the key for Update and Upsert: a notebook's write gathers its rows and commits once, so a failure leaves the table as it was; Replace deletes and then adds, two versions |
| Milvus | all four | no | by primary key: Insert checks none of the batch's keys exists first; Update sets the given fields of the entities that exist (`upsert` with `partialUpdate`); Upsert does both; Replace deletes every entity and loads. What was written before a failure stays |
| Ahnlich | all four | no | by the vector: Insert sets after checking none of the batch's keys exists; Update sets the given fields of entries that exist (a null removes the field); Upsert does both; Replace clears the store and loads. What was written before a failure stays |
| Ahnlich AI | all four | no | by the original input: Insert checks with `GETKEY`; Update and Upsert delete the entries by input and set them whole; Replace clears the store and loads. Insert, Update and Upsert need `STOREORIGINAL`: without it only Replace works. What was written before a failure stays |
| HelixDB | all four | no, each request is its own transaction | by a key: `$id`, or properties (every key property equal). Insert adds; Update sets the other columns of the matching elements (a null removes the property); Upsert does that and adds a row nothing matched; Replace drops every element of the label first. What was written before a failure stays |
| Weaviate | all four | no | by object id (`id` is the key; a whole number is the UUID that holds it): Insert loads after checking none of the batch's ids exists; Update patches the given properties and vectors of objects that exist (a null property is removed, a null vector is left as it is, with a note); Upsert does both; Replace deletes every object and loads. What was written before a failure stays |
| Redis, Valkey, Dragonfly | insert, update, upsert | no (each window of 1,000 rows is one `MULTI`/`EXEC`) | by the row's key (a table's first column, a search index's `id`): Insert is the bulk load; Update and Upsert run one `EVAL` per row that checks `EXISTS` and writes the hash (`HSET`) or the JSON document's members. What was written before a failure stays |
| Every other engine with a bulk load | Insert | no | its bulk load (see "Bulk transfer") |

### Engines and modes without it

| Engine | What is missing | Reason |
|---|---|---|
| CockroachDB, Redshift, CrateDB, H2, Denodo, RisingWave, Yellowbrick, Materialize, Fabric, Babelfish, Manticore, Hive/Impala/Spark (ODBC), Amazon Neptune | Every mode | No bulk load: their only insert path (`insert_script`) writes the values into the statement's text. |
| Drill, NetSuite | Every mode | Read-only. |
| Power BI | Every mode | A model has no row API (see [Power BI](#power-bi-semantic-models)). |
| ClickHouse, Timeplus | Update, upsert, replace | No transactions, and `UPDATE` / `DELETE` are asynchronous mutations: an atomic write by key is not possible. Insert works. |
| Cassandra, ScyllaDB, Keyspaces | Update, upsert, replace | An `INSERT` already replaces the row with the same primary key, and rows can only be addressed by it: an update by another key isn't possible, and there are no multi-row transactions. Insert works (it upserts by the primary key). |
| Redis, Valkey, Dragonfly | Replace | A table's rows are keys under a prefix, not one object to empty. Update and upsert work by the row's key (see [Import into an existing table by key](#import-into-an-existing-table-by-key)). |
| etcd | Update, upsert, replace | Key-value: the bulk load writes each key whole (insert is already "set"); there is no table to replace or column to match. Insert works. |
| Elasticsearch, OpenSearch, Solr | Update, upsert, replace | Indexing by `_id` replaces the document; there are no transactions. Explicit pending item: upsert by `_id` (`_bulk` `update` with `doc_as_upsert`). Insert works. |
| DynamoDB | Update, upsert, replace | `PutItem` replaces by the primary key; other keys can't address items. Insert works. |
| InfluxDB, TDengine, IoTDB, ksqlDB | Update, upsert, replace | Time series and streams: points are appended (or overwrite the same timestamp and tags); there's no update or delete by a key column. Insert works. |
| Snowflake, BigQuery, Databricks, Trino/Presto/Starburst, Athena, Dremio, Cloud Spanner, Firebird, SAP HANA, ODBC engines (Db2, Sybase, Informix, Teradata, Vertica…), Aurora DSQL, Flight SQL, Phoenix, Couchbase, Cosmos DB, CouchDB, Neo4j/Memgraph, OrientDB | Update, upsert, replace | **Explicit pending item.** Each needs its own staging step in its crate (a temporary or work table its bulk load reaches, and its `MERGE` / `UPSERT` / `UPDATE … FROM`, in a transaction where it has one); most have no container or emulator to test it against. Insert works through their bulk load. |

The notebook keeps these four modes; "insert only the new rows" is the
import's (next section).

## Import into an existing table by key

Importing a file into an existing table can match the file's rows to the
table's by a key (the primary key, a unique key or columns the user picks)
and update the rows that exist, update them and insert the new ones, or
insert only the new ones
([api-commands.md](api-commands.md#rows-that-already-exist-matching-by-key)).
Two paths, chosen per engine and per choice:

- **Engine:** the mode is in `Driver::write_modes`, so the driver writes by
  key itself (`Session::write_rows`, as a notebook's write cell does, plus
  `WriteMode::InsertNew`). SQL engines bulk load into a staging table and
  apply `UPDATE … FROM/JOIN` (or `MERGE … WHEN MATCHED`) and
  `INSERT … WHERE NOT EXISTS` in one transaction: a failure leaves the table
  as it was, and the counts are the engine's. Set-based statements are used
  rather than `ON CONFLICT` / `ON DUPLICATE KEY` / `MERGE … WHEN NOT
  MATCHED`: they need no unique index on the chosen columns, tell inserted
  from updated rows apart, and behave the same on every engine.
- **Lookup:** for every other engine DBine looks each batch's keys up with
  the driver's own server-side `IN` filter (`Driver::filtered_browse`), then
  writes the rows that exist with the driver's update script and the new ones
  with its insert script, one transaction per batch where the engine has
  transactions. The counts come from the lookup, not from guesses. A failed
  batch stops the import; the batches before it stay, and the message says
  how many rows they wrote.

**Tested against real servers** (`dbine-test-*` containers), every choice,
matching by the primary key and by another unique column, plus a repeated
key refused with nothing written: SQL Server 2022, PostgreSQL 16, MySQL 8,
MariaDB, Oracle 23, MongoDB 7, and SQLite and DuckDB files, on both paths
(the engine's, then every case again through the lookup); CockroachDB,
Firebird 5, ClickHouse and Elasticsearch 8 through the lookup
and Redis 8 (a search index's documents, through the engine)
(`src-tauri/src/commands/import_match_live_tests.rs`). FAISS and MongoDB's
"insert only the new ones" also in their driver tests; Redis 7 and 8,
Valkey 8 and its bundle, and Dragonfly in
`crates/drivers/redis/tests/write_by_key.rs` (table rows as hashes on every
server; search index documents on hashes and JSON where the server has
them).

| Engine | Update, upsert | Insert only the new ones |
|---|---|---|
| SQL Server, Azure SQL; PostgreSQL and the variants with `COPY`; MySQL, MariaDB, TiDB; Oracle; SQLite; libSQL; DuckDB | engine, one transaction | engine, one transaction |
| MongoDB, FerretDB, DocumentDB | engine (`update` with `upsert`) | engine (`$setOnInsert` with `upsert`: an existing document is left as it is) |
| Ahnlich, Ahnlich AI, FAISS | engine | engine (an existing key is skipped) |
| Qdrant, Chroma, Pinecone, LanceDB, Milvus, HelixDB, Weaviate, kdb+ | engine | lookup |
| Redis, Valkey, Dragonfly | engine: one `EVAL` per row that checks `EXISTS` and writes, a window of 1,000 rows per `MULTI`/`EXEC`, counted by each script's reply | engine (the same script; an existing key is skipped) |
| InfluxDB (1, 2 and 3), GreptimeDB; ksqlDB's streams | not offered: the engine only appends rows | lookup |
| Every other engine an import writes into: CockroachDB, Redshift, CrateDB, H2, Yellowbrick, Materialize, RisingWave, Fabric, Babelfish, Snowflake, BigQuery, Databricks, Trino/Presto/Starburst, Athena, Dremio, Cloud Spanner, Firebird, SAP HANA, the ODBC engines (Db2, Sybase, Informix, Teradata, Vertica…), Aurora DSQL, Phoenix, ClickHouse, Timeplus, Cassandra, ScyllaDB, Keyspaces, Elasticsearch, OpenSearch, Solr, DynamoDB, Couchbase, Cosmos DB, CouchDB, Neo4j/Memgraph, OrientDB, TDengine, IoTDB, ksqlDB's tables | lookup | lookup |

**Redis, Valkey, Dragonfly.** A row is found only by its Redis key, so the
key to match by is the one that names it: a search index's `id` (the
document's key, which the index's structure lists first as its primary key)
or, for a table's rows written as hashes `<table>:<first column>`, the first
column; matching by a field is refused with that reason. An update writes
the row's fields into the existing hash (`HSET`) or the existing JSON
document's top-level members (`JSON.SET` per member: not every server has
`JSON.MERGE`), so the fields the file doesn't carry stay; an empty cell
leaves its field as it was (Redis has no NULL). Redis doesn't roll back a
transaction: a row the server refuses fails the import, and the message
says how many rows were written before it.

**Engines that only append rows.** InfluxDB, GreptimeDB and ksqlDB's
streams can't change a row in place (a point or an event is written again,
never updated): the driver says so in `Capabilities::append_only`, the
dialog disables "update" and "update and insert" for those targets with
the reason (without asking the server), and the import refuses them before
reading the file, so it never stops halfway at the first row to update.
"Insert all" and "insert only the new ones" stay.

Engine notes for the lookup path:

- **ClickHouse, Timeplus:** no transactions; an update is an asynchronous
  mutation (`ALTER TABLE … UPDATE`) per row, applied in order by the server
  shortly after the import ends. **Explicit pending item:** a native path
  that updates a batch in one mutation (or through a `ReplacingMergeTree`
  insert), since many mutations are costly on large tables.
- **Cassandra, ScyllaDB, Keyspaces, DynamoDB:** an update addresses the row
  by its primary key; matching by another column needs the engine to filter
  by it (Cassandra: an index or `ALLOW FILTERING`).
- **Documents (Elasticsearch, OpenSearch, Solr, CouchDB, Couchbase):** a
  document found by the key is written by its own `_id` (as the grid edits
  it). No transactions; a written document is searchable after the index's
  refresh. One lookup reads at most 10,000 documents (the search engines'
  default result window): a custom key that isn't unique and matches more
  stops the import.
- **TDengine, IoTDB:** an update writes the row again with its timestamp
  (the engine keeps the last write for the same time and tags).

### Engines without it

| Engine | Reason |
|---|---|
| etcd | Key-value with no tables: an import doesn't write into an existing table. |
| Drill, NetSuite, Power BI | Read-only for imports. |

An engine that can't look rows up stops the import with the reason before
writing anything (the first batch's lookup comes before its writes).

## Copy connection string

**Copiar cadena de conexión…** ([`connection-strings.md`](connection-strings.md)) is in **all engines**: each gets at least its native URI, DSN or connection string, and the formats of the client libraries that reach it (the per-engine list is in that page). It adds no methods to the driver: the strings are built in `src-tauri/src/connstring` from the saved connection's fields.

**Tested:** unit tests per format family (escaping of `; = { } @ : / % ' "` and spaces in the password, TLS mapping, placeholders against values, the tunnel's real host, SQL Server's sign-in methods, IAM tokens) and URIs parsed back with a URL parser; a test checks that every driver has a format and is listed in the page. The strings are not tested by connecting with each client library.

| Engine | What is missing | Reason |
|---|---|---|
| Every engine but the PostgreSQL family | libpq keyword/value | It is libpq's own format. |
| Engines without a URI form (SQL Server family, Oracle, ODBC engines, Cassandra family, cloud warehouses reached by JDBC/ODBC) | URI | The engine or its clients have no URI form; their native string is ADO.NET (SQL Server), Easy Connect (Oracle), the ODBC string or a configuration object. Go's `sqlserver://` and `oracle://` URLs are listed as Go. |
| Engines DBine reaches through ODBC (Db2, Teradata, Informix, Sybase…), and Ingres, dBase, the generic ODBC driver | Node.js, Go | Their clients for those languages take the same ODBC string (node-odbc, `database/sql` with an ODBC driver). |
| Actian Ingres, dBase files, the generic ODBC driver | JDBC | Ingres' JDBC URL names its Data Access Server port, which isn't the port DBine connects to; dBase files and a generic DSN have no JDBC driver. |
| ODBC engines without a mainstream .NET provider (Informix, Netezza, Exasol, Hive, Impala, Ignite, MonetDB, Mimer…) | ADO.NET | No maintained ADO.NET provider; `System.Data.Odbc` takes the ODBC string. |
| ODBC engines without a SQLAlchemy dialect the Python export uses | SQLAlchemy | pyodbc takes the ODBC string (the Python export uses it the same way). |
| SQL Server with Windows or Entra ID sign-in, Fabric | SQLAlchemy | The export's dialect (pymssql) has no Entra ID or integrated sign-in; ODBC (`mssql+pyodbc` with the ODBC string) covers them. |
| MongoDB, DocumentDB, FerretDB | Everything but the URI | Every official driver (Node.js, Python, Java, Go, .NET) takes the same `mongodb://` URI. |
| Redis, Valkey, Dragonfly | JDBC, ODBC | Key-value: the clients take the `redis://` URI (or StackExchange.Redis' configuration string). |
| Neo4j, Memgraph, Neptune | User and password in the URI | Bolt URIs carry no credentials: the drivers take them apart (the Node.js object has them). Neptune: no JDBC (it signs in with IAM, not a password). |
| Couchbase, etcd, Arrow Flight SQL, Dremio | Credentials in the URI | Their connection strings carry no credentials; the clients take them apart (Couchbase's Node.js object has them). |
| HTTP engines (Elasticsearch, OpenSearch, Solr, CouchDB, ksqlDB, OrientDB, IoTDB, InfluxDB 1) | ADO.NET, ODBC, Go | They are reached over HTTP; the URL (with basic credentials where they take them) is what their clients use. |
| InfluxDB 2 and 3 | Token in the URL | The token goes in a header: it is in the Node.js object. |
| Azure Cosmos DB | Every format but its connection string | The SDKs (.NET, Node.js, Python, Java) take the `AccountEndpoint=…;AccountKey=…` string. |
| Amazon DynamoDB | Connection string | There is none: the AWS SDK takes a region, an endpoint and credentials (an SDK configuration object). |
| Power BI | URI, ADO.NET, JDBC, ODBC, Node.js, Go, SQLAlchemy | A model isn't reached at a server address: the formats are XMLA (when the workspace is known; only on Premium, Premium Per User and Fabric capacity), the REST call `executeQueries` and a Python sign-in with azure-identity. |
| Amazon Athena, BigQuery, Spanner | URI, ADO.NET, Node.js | No connection string beyond JDBC/ODBC and SQLAlchemy; the cloud SDKs take a project or region and the cloud's credentials. BigQuery and Spanner: no ODBC string either (their ODBC drivers are configured with a key file in a DSN). |
| DuckDB, SQLite | Credentials | Embedded files: no server and no sign-in. A folder of files (CSV / Parquet / JSON) is only its path. |
| Every engine | Secrets with Vault database credentials | Leased credentials DBine revokes on disconnect: not copied. |
| Engines signed in with cloud IAM | The password | It is a temporary token: the string carries `${DB_IAM_TOKEN}`. |

## Connection encryption

Each engine's TLS options use its own names and values (docs/tls-options.md).
New connections are encrypted with the server's certificate verified wherever
the engine supports it. The engines below have no TLS, or their TLS can't be
set from DBine yet.

### Engines without TLS

| Engine | Reason |
|---|---|
| `firebird` | Firebird has no TLS listener. Its wire protocol has its own encryption (SRP authentication plus Firebird's wire crypt), which DBine's client uses. |
| `zen` | Actian Zen's wire encryption is its own (Blowfish), set in the client's and the server's configuration; it is not TLS, and the ODBC driver has no keyword for it. |
| `mimer` | Mimer SQL encrypts with its own protocol (`NetworkEncryption` on the server), not TLS. |
| `nuodb` | The NuoDB ODBC driver doesn't pass the TLS options (`trustStore`, `verifyHostname`) that the C++ and JDBC drivers have. |
| `cubrid` | CUBRID encrypts only from JDBC and CCI (`useSSL`); the ODBC driver doesn't pass it. |

`duckdb`, `duckdb_files` and `sqlite` are local files, and `access` and
`dbase` local ODBC files: there is no connection to encrypt. `odbc` (a DSN or
a typed connection string), `iris` and `cache` (`SSLDefs.ini`) take TLS from
the driver's configuration or the string the user types.

### ODBC presets: what the drivers can't do

- **No server-name override** (Db2, Teradata, Vertica, Simba Hive / Impala /
  Spark, MonetDB): through an SSH tunnel a mode that checks the host name is
  refused, naming the option that verifies only the CA
  (`SSLClientHostnameValidation=OFF`, `SSLMode=Verify-CA`,
  `AllowHostNameCNMismatch=1`; MonetDB: `CERTHASH`). OpenEdge
  (`HostNameInCertificate`) and SQL Anywhere (`certificate_name`) get the real
  server's name.
- **Chain only, never the host name:** Ignite and Ignite 3 (`SSL_MODE=require`),
  Informix and GBase 8s (`onsocssl`), Netezza (`onlySecured`). Not documented
  by the vendor, so not claimed: Db2 for i (`SSL=1`), Exasol, Ocient (`TLS=ON`)
  and Altibase.
- **No skip-verify option:** Db2, Informix / GBase 8s, Db2 for i, Ignite,
  MonetDB (pin with `CERTHASH` instead), Teradata and Vertica (use `Require` /
  `require`). Netezza encrypts without verifying only as `preferredSecured`.
- **No CA keyword:** Informix / GBase 8s (the GSKit keystore in `conssl.cfg`),
  Db2 for i (the system store), Vertica (`root.crt`), Ocient.
- **No plaintext option:** Ocient's ODBC driver documents only `UNVERIFIED` and
  `ON`.
- **Pending confirmation** (still listed in `NOT_YET_MIGRATED`): `sybase` (FreeTDS and
  SAP's driver spell TLS differently and the form can't tell them apart),
  `sqream` (whether its `Ssl` verifies the certificate isn't documented),
  `virtuoso` (verifying needs a client certificate; `ENCRYPT=1` doesn't
  verify), `heavydb` (different keywords on Linux and Windows), `dameng` (the
  server picks the mode; the client can't require TLS), `ingres` (TLS is the
  `tls` protocol of the vnode; its use from ODBC isn't confirmed), `maxdb` and
  `machbase` (no documented ODBC TLS).

### Certificate pinning ("don't verify" modes)

The modes that don't verify the chain pin the server's certificate on the
first connection and accept only that one afterwards (`tls_pin`,
[`tls-options.md`](tls-options.md)), and verify-ca checks the chain without
the host name, on: PostgreSQL and its whole family (`sslmode=require`,
`prefer`, `allow`), Aurora DSQL (always verified), the HTTP engines
(ClickHouse, Couchbase, CouchDB, Dremio, Drill, Elasticsearch / OpenSearch,
etcd, OrientDB, Trino, Solr, Qdrant, Chroma, Milvus, InfluxDB, IoTDB, ksqlDB, TDengine, Phoenix,
Cosmos DB), Neo4j and Memgraph (`bolt+ssc`), Neptune
(`sslSkipCertValidation`), Redis / Valkey / Dragonfly (`insecure`) and
Cassandra / ScyllaDB (`validate=false`; one pin per connection, so on a
cluster whose nodes each have their own self-signed certificate only the
matching nodes are used).

These keep accepting any certificate in their "don't verify" mode, because
their client can't take a certificate verifier of DBine's:

| Engine | Reason |
|---|---|
| SQL Server family (`sqlserver`, `azuresql`, `babelfish`) | tiberius only offers `trust_cert` / `trust_cert_ca`; it has no custom verifier (DBine's patched copy could add one later). |
| MySQL family, MariaDB, OceanBase | mysql_async's `SslOpts` only takes root certificates and its `danger_accept_invalid_*` flags; no custom verifier. |
| MongoDB family | The driver's `TlsOptions` only has `allow_invalid_certificates` / `allow_invalid_hostnames`. |
| SAP HANA | hdbconnect_async builds its rustls config internally; it only offers the `ServerCerts` choices and `tls_without_server_verification()`. |
| ODBC presets | TLS is the ODBC driver's own; DBine only passes its keywords. |

Oracle and Arrow Flight SQL have no "don't verify" mode, and Firebird has no
TLS.

### HTTP, gRPC and cloud engines: what the clients can't do

| Engine | Missing | Reason |
|---|---|---|
| Arrow Flight SQL (`flightsql`) | `disableCertificateVerification` | tonic, the gRPC client, has no way to skip the certificate check (it would take a TLS connector of our own). A server with a private or self-signed certificate needs its CA in `tlsRootCerts`. |
| Ahnlich, Ahnlich AI | Skipping the certificate check | tonic, the gRPC client, has no way to skip the certificate check (it would take a TLS connector of our own), so TLS is on or off and, when on, always verified. A server with a private or self-signed certificate needs its CA file (`caCert`, in PEM). Ahnlich asks for TLS when the server asks for authentication (`--enable-auth`); a server without it speaks plain. |
| Azure Cosmos DB (`cosmosdb`) | A CA file | The SDKs' connection string has no option for one. The emulator's self-signed certificate is accepted with `DisableServerCertificateValidation`. |
| InfluxDB, IoTDB, TimechoDB, ksqlDB, TDengine, Phoenix, Avatica, Cosmos DB, libSQL through an SSH tunnel to a server given by its IP address | Verifying the certificate | The HTTP client checks the name it dials, and through the tunnel that is 127.0.0.1. With a host name the driver keeps it for the check; with an IP address it refuses to connect unless the host-name check (or the whole check) is off. |

## Function completion

The editor's completion of functions ([`query-editor.md`](query-editor.md#function-completion)) is in **every engine that has a catalog DBine can reach**. It takes the list from `Session::function_catalog` (default `Unsupported`). What each engine offers is its own: SQL functions, or what plays their part in its language (Redis, Valkey, Dragonfly and etcd commands; MongoDB, FerretDB, DocumentDB and CouchDB operators; Solr function queries; Cypher and Flux functions; q's functions). Descriptions come only from the server, as it writes them: a static catalog has none.

Two sources, in this order:

1. **The server's catalog**, read with a single query or command, where the server lists its functions. The list then follows the server's version and installed extensions and includes the user's own functions with their schema. If the read fails (missing permission, an old version, the feature not compiled in), the driver falls back to the static catalog instead of returning an error.
2. **A static catalog** built from the engine's documentation (aggregates, string, numeric, date, JSON, window and table functions; internal and undocumented functions left out), where each function that arrived in a later version carries it, and the list is filtered by the server's version.

The user's stored procedures are in the catalog too, as `Procedure` entries that the editor offers only after `EXEC` and `CALL`; which engines list them is in the column **Procedures in the catalog** of [Routine parameters](#routine-parameters).

Enterprise (gateway) connections get no functions yet: the gateway doesn't forward the new call, so the editor shows none for them until it does. This is an explicit pending item (see the end of this section).

### PostgreSQL, SQLite, DuckDB and their family

| Engine | Where its functions come from | Left out |
|---|---|---|
| PostgreSQL, Aurora PostgreSQL, Cloud SQL for PostgreSQL, AlloyDB, TimescaleDB, YugabyteDB, Greenplum, Greengage DB, Apache Cloudberry, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, KingbaseES, openGauss, Yellowbrick | `pg_proc`: one entry per overload, with its arguments and result and the server's comment as description. The kind (aggregate, window, set-returning, scalar) comes from `prokind` (`proisagg` and `proiswindow` before 11). Extensions' and the user's functions carry their schema. Procedures (11+) are listed as `Procedure`, offered only after `CALL`. If the query fails or is empty: PostgreSQL's documented functions for the server's version | Trigger and event-trigger functions and handlers; what only the server calls (functions that take or return `internal` or `cstring`, type input and output, index support, the aggregates' transition, final, combine, serialization and moving-aggregate functions, the range types' canonical and difference functions); the functions behind operators that the documentation doesn't list; undocumented `pg_catalog` functions; each engine's internal schemas (`crdb_internal`, `_timescaledb_*`, `dbe_perf`…) |
| CockroachDB | `pg_proc`, which lists its built-ins with descriptions, and the user's functions | As above |
| Amazon Aurora DSQL | `pg_proc` with the user's SQL functions; if refused, PostgreSQL 16's documented functions | As above |
| Materialize | `mz_catalog.mz_functions`, with argument, variadic and result types | `mz_internal` and `mz_unsafe`. If the read fails: the SQL standard's functions |
| CrateDB | Its `pg_proc` (built-ins and the user's functions), with type names from `pg_type` (`any` if that can't be read) | Its names for operators and syntax (`op_and`, `subscript`, `_cast`…). If the read fails: the SQL standard's functions |
| RisingWave | Static catalog (its `pg_proc` is empty), filtered by the version in `version()`, plus the user's functions from `rw_catalog.rw_functions` | |
| H2 (PostgreSQL protocol) | Static catalog filtered by `H2VERSION()`, plus `CREATE ALIAS` and `CREATE AGGREGATE` routines from `INFORMATION_SCHEMA.ROUTINES` (an alias of a method without a result is a `Procedure`) | |
| Amazon Redshift | Static catalog from its SQL reference (its `pg_proc` keeps PostgreSQL 8.0's functions, most of which the compute nodes don't run), plus the user's functions and stored procedures from `pg_proc_info` (`prokind` `f` and `p`; `pg_proc` if that view can't be read, where procedures read as functions) | Functions that run only on the leader node |
| Denodo | Static catalog of VQL's functions (its PostgreSQL interface lists none) | |
| SQLite | `pragma_function_list` and `pragma_module_list` on the connection (so the build's options and loaded extensions count), with argument names from SQLite's documentation. Without the pragma: the documented functions for the library's version | |
| libSQL / Turso | The same pragmas on the server, including libSQL's own and bundled-extension functions. Otherwise: SQLite's documented functions for the server's version | |
| DuckDB, CSV / Parquet / JSON files | `duckdb_functions()`: built-ins with their parameters, result and description, loaded extensions' functions and the user's macros, plus a static list of DuckDB's window functions (the binder, not that list, has them) | Argument lists stop after 6 parameters |

**Tested against real servers:** PostgreSQL 16, CockroachDB, TimescaleDB, YugabyteDB, Greengage 6 (PostgreSQL 9.4, the older query form) and 7, Apache Cloudberry, openGauss, Materialize, CrateDB, RisingWave 3.1, H2, SQLite, libSQL and DuckDB; Aurora DSQL through its password login against PostgreSQL 16. Following the vendors' documentation only: Redshift, KingbaseES, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, AlloyDB, Cloud SQL, Aurora PostgreSQL, Yellowbrick and Denodo.

### MySQL, SQL Server and their family

| Engine | Built-in functions | User functions |
|---|---|---|
| MySQL, Aurora MySQL, Cloud SQL for MySQL | The server's help tables (`mysql.help_topic`, with its descriptions) completed by a static catalog filtered by version; the static catalog alone when the tables are empty or unreadable. MySQL Enterprise, internal and loadable-function topics are left out | Stored functions (`information_schema.ROUTINES`); loadable functions from `performance_schema.user_defined_functions` (8.0+) or `mysql.func` |
| MariaDB | The same. Spider's functions only once Spider is installed | Stored functions; loadable functions from `mysql.func` |
| TiDB | `SHOW BUILTINS` without its operators, with arguments, aggregates and window functions from a static catalog | None (TiDB has no stored functions) |
| StarRocks, Apache Doris, VeloDB | `SHOW FULL BUILTIN FUNCTIONS` (Doris 4 lists names only; arguments and kinds from a static catalog) | `SHOW FULL FUNCTIONS` and the global ones |
| Databend | `system.functions` without operators and planner internals (server syntax and description for aggregates only), plus static window and table functions; static catalog if it can't be read | `system.user_functions` |
| OceanBase (MySQL mode) | Static catalog filtered by OceanBase's version | Stored functions from `information_schema.ROUTINES` |
| SingleStore | Static catalog | Stored functions from `information_schema.ROUTINES` |
| Manticore Search, GreptimeDB | Static catalog (neither lists its functions) | None |
| SQL Server (also the legacy-TLS driver) | Static T-SQL catalog filtered by `ProductVersion` | `sys.objects` and `sys.all_parameters` (scalar, table-valued, CLR, aggregate) with schema, result type and `MS_Description` |
| Azure SQL Database, SQL database in Fabric | The whole T-SQL catalog | As SQL Server |
| Azure SQL Managed Instance | The whole catalog on the always-up-to-date policy; that SQL Server release's on its update policy | As SQL Server |
| Azure Synapse (dedicated and serverless) | SQL Server 2019's, plus `GREATEST`, `LEAST`, `JSON_PATH_EXISTS` and `PRODUCT` | As SQL Server |
| Fabric Data Warehouse and SQL analytics endpoint | The whole catalog without the vector and AI functions, `CURRENT_TIMEZONE_ID`, `JSON_CONTAINS`, `REGEXP_MATCHES` and `REGEXP_SPLIT_TO_TABLE`; plus `MEDIAN` | As SQL Server |
| Babelfish for PostgreSQL | The T-SQL names it implements, read from its catalog, with the T-SQL catalog's arguments | As SQL Server (`sys.all_parameters`, with `MS_Description`) |
| SAP ASE (Sybase) | Static catalog | Functions from `sysobjects` type `SF` (through ODBC) |

`CURRENT_TIMESTAMP`, `CURRENT_DATE`, `CURRENT_USER`, `SESSION_USER`, `SYSTEM_USER` and `USER` (SAP ASE: `USER`) are written without parentheses; the editor completes them as keywords, not as functions. Fabric reached through a plain SQL Server connection reports the same edition as Synapse serverless and gets Synapse's list.

**Tested against real servers:** MySQL 8.4, MariaDB 11.8, TiDB 8.5, StarRocks 4.1, Doris 4.1, GreptimeDB 1.2, SQL Server 2022 and Babelfish. Following the vendors' documentation only: Databend (its server path), OceanBase, SingleStore, Manticore Search, Azure SQL, Synapse and Fabric, and SAP ASE (its catalog is checked to parse).

### Oracle, SAP HANA, Firebird and ODBC engines

| Engine | Where its functions come from |
|---|---|
| Oracle, Oracle Autonomous Database | The documented SQL functions for the server's release, plus any documented function `V$SQLFN_METADATA` lists; the schema's functions, package functions, aggregates and pipelined table functions from `ALL_PROCEDURES` and `ALL_ARGUMENTS`. No built-in has a description: the view's own description only repeats the function name |
| SAP HANA | The SQL Reference's built-ins for the server's version (HANA lists none), plus the schema's functions from `SYS.FUNCTIONS` with their parameters |
| Firebird | The Language Reference's built-ins for the engine's version, plus `RDB$FUNCTIONS`: the database's functions, UDFs, public package functions and the system packages' functions, with their `COMMENT ON` text as description. A function declared only in a package body is left out (it can't be called from outside) |
| IBM Db2 (LUW) | `SYSCAT.ROUTINES` (SYSIBM, SYSFUN and the user's schemas), plus the documented built-ins the catalog doesn't list (`CAST`, the SQL/XML and SQL/JSON constructors, window functions, special registers); a static catalog by version if that read fails |
| IBM Db2 for i, Db2 for z/OS | Db2 LUW's static list without its LUW-only functions (the Netezza and Oracle compatibility sets), not filtered by version |
| Apache Hive, Cloudera CDP, Spark Thrift Server, Apache Kyuubi | `SHOW FUNCTIONS`; kinds and arguments from a static catalog, which is also the fallback |
| Apache Impala | `SHOW [AGGREGATE \| ANALYTIC] FUNCTIONS IN _impala_builtins` with signatures and result types, plus the current database's functions |
| MonetDB | `sys.functions` with `sys.args`, without its internal helpers |
| Informix, GBase 8s, Teradata, Vertica, Exasol, Netezza, Altibase, CUBRID, SAP SQL Anywhere, SAP ASE, Access, dBase | A static catalog per engine, filtered by the server's version where the numbering allows it (GBase 8s, Access and dBase are not filtered) |
| SQL Server, Oracle and SQLite behind the generic ODBC preset | The shared catalog of that engine, recognized by the DBMS name and filtered by `SQL_DBMS_VER`; SQL Server's list is whole on Azure SQL, Managed Instance, Synapse and Fabric |
| Dameng | The Oracle functions DM8 also documents (about 130 names) |
| Generic ODBC and Ocient, Virtuoso, Ingres, Mimer, InterSystems IRIS and Caché, Progress OpenEdge, Actian Zen, SQream, SAP MaxDB, NuoDB, HeavyDB, Machbase, Apache Ignite 2 and 3, NetSuite | The ODBC scalar functions the driver reports (`SQLGetInfo`) plus the SQL standard's functions. None of these engines has a catalog DBine can read |

On every ODBC engine whose built-ins are static or generic, the user's functions come from the driver (`SQLProcedures` and `SQLProcedureColumns`), or from `sys.objects` on SQL Server and `sysobjects` on ASE. A function whose arguments the driver doesn't give shows `(...)`. The ODBC names that only work as escapes (`UCASE`, `LCASE`, `IFNULL`, `DAYOFWEEK`, `CURDATE`…) are left out, because a bare call fails where the engine lacks the name.

**Tested against real servers:** Oracle 23, Firebird 5.0, and SQL Server through the generic ODBC preset. The other engines in this table follow the vendors' documentation and are covered by unit tests only (see the pending items below).

### Analytics and cloud SQL

| Engine | Where its functions come from |
|---|---|
| ClickHouse | `system.functions` and `system.table_functions`: built-ins with the server's documentation (arguments, result and description from 23.x; names and kinds on 22.x), aliases and the user's SQL functions. Window functions are recognized by name. If the read fails: a static catalog generated from ClickHouse 26.9, filtered by the version that added each function |
| Timeplus Proton | The same tables; its own static catalog as fallback |
| Trino, Starburst, Presto | `SHOW FUNCTIONS` (each overload's types, kind and description), plus the user's SQL routines in the session's schema (not inside an open transaction); a static catalog (Trino 483, Presto 0.299) as fallback |
| Amazon Athena | `SHOW FUNCTIONS` (engine version 3 runs Trino); if the workgroup refuses it, Trino's documented built-ins |
| Databricks, Azure Databricks | `SHOW FUNCTIONS` for the names (built-ins and the user's functions in the current schema); kinds and arguments from a static catalog of Databricks' documentation. Generators (`explode`, `inline`, `stack`…) are offered both in the select list and in `FROM`. A name the catalog lacks is offered as a scalar function |
| Snowflake | `SHOW FUNCTIONS` (built-ins and the user's functions in scope, with signatures, aggregate and table flags and descriptions); if it fails, a static catalog of the documented functions, names and kinds only, including `SNOWFLAKE.CORTEX`, `SNOWFLAKE.CORE` and `SNOWFLAKE.LOCAL` |
| Google BigQuery | The built-ins from a static catalog of the GoogleSQL documentation (BigQuery has no versions), plus the user's functions and table functions from the region's `INFORMATION_SCHEMA.ROUTINES`; the session dataset's view when the region's can't be read or reads empty with no location set |
| Google Cloud Spanner | The built-ins from a static catalog of the GoogleSQL documentation for Spanner (graph functions included), plus the change streams' read functions from `INFORMATION_SCHEMA.ROUTINES` (on the emulator, from `CHANGE_STREAMS`) |
| Dremio | `/apiv2/sql/functions`, the list its SQL editor completes from, plus the user's functions from `sys.user_defined_functions`. Servers without that endpoint: a static catalog generated from Dremio 26, where only the few entries that name a version are filtered |
| Apache Drill | `sys.functions` (1.15+): built-ins and UDF-jar functions, with overloads folded per name and argument count; kinds and window functions from a static catalog generated from Drill 1.22 (also the fallback) |
| Arrow Flight SQL | Depends on the server behind it. DuckDB (GizmoSQL): `duckdb_functions()`. SQLite: `pragma_function_list`, or SQLite's static catalog. DataFusion and InfluxDB 3: `information_schema.routines`. Dremio: Dremio's catalog for the server's version plus `sys.user_defined_functions`. Any other server: the names `GetSqlInfo` reports plus the SQL standard's functions |

**Tested against real servers:** ClickHouse (latest and 22.8), Timeplus Proton, Trino 483, Presto 0.299, the BigQuery and Spanner emulators (the BigQuery emulator has no `ROUTINES`, so its user functions aren't tested), Dremio OSS 26, Apache Drill 1.22, and GizmoSQL with its DuckDB and SQLite backends. Snowflake, Databricks, Amazon Athena, Dremio over Flight SQL and the DataFusion path of Flight SQL follow the vendors' documentation and are covered by unit tests only.

### Time series, streaming and others

| Engine | Where its functions come from | Left out |
|---|---|---|
| InfluxDB 1 (InfluxQL) | Static, from the InfluxQL reference, filtered by the server's version | `HISTOGRAM()`: documented but not implemented. Through InfluxDB 2 or 3's compatibility API the whole 1.x list is offered, unfiltered |
| InfluxDB 2 (Flux) | The prelude from the server's `/api/v2/query/suggestions`; the standard library's packages from a static catalog filtered by the server's Flux version, each with its import path. All static when the suggestions can't be read | Internal, testing and contrib packages. `date/boundaries` from Flux 0.177.1 on, where its functions only fail (`experimental/date/boundaries` is offered) |
| InfluxDB 3 (SQL) | `information_schema.routines`, with the server's descriptions; a static catalog (3 Core 3.11) if it can't be read | The internal `influx_*` functions |
| Apache IoTDB, TimechoDB | `SHOW FUNCTIONS` (built-ins and UDFs), with arguments from the static catalog, filtered by version when the list can't be read | UDFs that aren't `AVAILABLE` (2.x); the table model's functions |
| TDengine | Built-ins from a static catalog filtered by the server's version, plus the user's UDFs from `information_schema.ins_functions` | UDFs show no arguments |
| ksqlDB | `SHOW FUNCTIONS`, with arguments from a static catalog built from the server's `DESCRIBE FUNCTION`; `CAST` added. Table functions are offered as scalars, because ksqlDB calls them in the select list | Confluent's test UDFs. UDFs the static catalog doesn't know show no arguments |
| Apache Phoenix | Static, from its language reference (its JDBC metadata lists no functions) | The user's functions (see the pending items) |
| Apache Calcite Avatica | The server's JDBC function lists plus the SQL standard's functions | |
| OrientDB | Bundled, full-text and spatial functions from a static catalog filtered by the server's version, plus the database's own functions (`OFunction`) | Methods (`.append()`…), called after a dot |
| KDB+ | One request: q's keywords that are functions (`.Q.res`), `.q`'s named functions and the user's functions per namespace with their parameters (`[x;y]`); a static catalog if it can't be read | kdb+'s own namespaces (`.q`, `.Q`, `.h`, `.j`, `.o`, `.s`, `.z`) and DBine's staging one; q-sql and control words (completed as keywords) |
| Azure Cosmos DB | Static catalog of the system functions (126), taken from each function's page. The service has no version | The user's functions (see the pending items) |
| Power BI (DAX) | `INFO.FUNCTIONS()` (names, parameters, return type and the server's description) plus the model's own DAX functions (`INFO.USERDEFINEDFUNCTIONS()`), where the model takes `executeDaxQueries` and the user may run them; otherwise a static catalog of 457 functions from the DAX reference and the `INFO` pages (no descriptions) plus the model's functions from its definition. Kinds: `Table` for functions that return tables, `Aggregate` for the aggregators, `Scalar` for the rest. Dotted names (`INFO.VIEW.TABLES`) are offered whole | Functions that are only syntax |

**Tested against real servers:** TDengine 3.3 and 3.4, kdb+ 5, InfluxDB 2.9, InfluxQL 1.8, InfluxDB 3.11, IoTDB 1.3 and 2.0 (also as TimechoDB), ksqlDB (Confluent Platform 7.7), Phoenix 5.0, OrientDB 3.2 and the Cosmos DB emulator. The IoTDB and ksqlDB tests check that the catalog has exactly the server's `SHOW FUNCTIONS` names, and the Flux test that the prelude is the server's suggestions.

### NoSQL and graph

| Engine | Where its functions come from |
|---|---|
| Redis, Valkey | `COMMAND DOCS`: every command the server has, modules included, with its arguments and the server's summary; subcommands as `CLIENT KILL`. Redis 6 and older: the names `COMMAND` lists with the arguments of the static catalog (from Redis's command reference, filtered by the `redis_version` the server reports). Inside an open `MULTI` nothing is sent: the static catalog |
| Dragonfly | `COMMAND` (it refuses `COMMAND DOCS`), with arguments and subcommands from the static Redis catalog |
| etcd | The `etcdctl` commands the editor runs, filtered by the server's version (static) |
| MongoDB, FerretDB | Aggregation stages and operators, query and update operators and system variables from the MongoDB manual, filtered by the version the server reports, plus the shell methods the console accepts (static: MongoDB lists none) |
| Amazon DocumentDB | The operators AWS documents as supported, filtered by DocumentDB's version, plus the shell methods (static) |
| CouchDB | The Mango selector operators, filtered by version (`$allMatch` from 2.1, `$keyMapMatch` from 3.2, `$beginsWith` from 3.4) (static) |
| Couchbase | Static SQL++ built-ins filtered by the server's version, plus the user's functions from `system:functions` (7.0+) |
| Amazon DynamoDB | The PartiQL functions (`EXISTS`, `BEGINS_WITH`, `ATTRIBUTE_TYPE`, `CONTAINS`, `SIZE`); the service has no versions |
| Apache Cassandra | Static CQL built-ins filtered by version (the `current*` functions from 4.0, `cast` from 3.2, 5.0's snake_case, math, masking and vector functions; `dateOf` and `unixTimestampOf` until 5.0), plus the user's functions and aggregates from `system_schema` |
| ScyllaDB | Its own static catalog, by its own versions, plus the user's functions and aggregates from `system_schema` |
| Amazon Keyspaces | The scalar functions its guide lists; it has no aggregates or user functions |
| HelixDB | A static catalog: the functions of the Cypher profile it accepts and the keys of a native query. HelixDB lists none and reports no version |
| Neo4j | `SHOW FUNCTIONS` (4.3+) or `dbms.functions()`: built-ins and installed plugins' functions (APOC, GDS…) with the server's descriptions. If the server refuses both, or inside an explicit transaction, the built-ins of the server's version (static) |
| Memgraph | Its documented built-ins by the version `SHOW VERSION` gives (for example `nullIf` from 3.14), plus the query modules' functions from `mg.functions()` |
| Amazon Neptune | The openCypher functions its guide lists, by engine release (static); Neptune has no user functions |
| Solr | Its function queries by version (static), offered inside the console's JSON string values. On SolrCloud, also Parallel SQL's functions from the Solr Reference Guide on the console's SQL lines: `COUNT`, `MIN`, `MAX`, `SUM`, `AVG`, plus `COUNT(DISTINCT …)` and `APPROX_COUNT_DISTINCT` from 8.10. They are offered only when the first collection's `/sql` handler loads (on Solr 9 the SQL module has to be installed); if that can't be told (no permission, no answer), they are offered. The guide documents no scalar functions (Calcite's aren't pushed down to Solr). A standalone server runs no SQL, so it gets none |

**Tested against real servers:** Redis 7.4 and 6.2, Valkey 9, Dragonfly 2, etcd 3.5, MongoDB 7, CouchDB 3.5, Couchbase 8.0 (Enterprise and Community), DynamoDB Local, Cassandra 5.0, ScyllaDB 2026.3, Neo4j 5.26, Memgraph 3.13 and Solr 9.10. Following the vendors' documentation only (unit tests): FerretDB, Amazon DocumentDB, Amazon Keyspaces and Amazon Neptune.

### Elasticsearch, OpenSearch and Open Distro

The consoles' JSON lines (the query DSL) call no functions. Their SQL lines (those starting with `SELECT`, `SHOW`, `DESCRIBE` or `DESC`) get the SQL functions below, and only there. Elasticsearch runs those lines through `_sql`, OpenSearch through `_plugins/_sql` and Open Distro through `_opendistro/_sql`. Solr's SQL lines are in the Solr row above.

| Engine | Where its functions come from |
|---|---|
| Elasticsearch | `SHOW FUNCTIONS` (one request; the `/_sql` endpoint exists from 7.0), with arguments and result types from a static catalog of the Elasticsearch SQL reference, plus `EXTRACT`, `MATCH` and `QUERY`, which the reference documents and the server doesn't list. `CASE` is left out (syntax, not a call). If the request is refused (401, 403, 5xx or no answer): the static catalog filtered by the server's version. Without an SQL endpoint (before 7.0, the OSS distribution, SQL disabled): none |
| OpenSearch | Static catalog of the SQL plugin's documented functions (SQL, not PPL; the plugin refuses `SHOW FUNCTIONS`), filtered by the plugin's version from `_cat/plugins`; none when the plugin isn't installed; filtered by OpenSearch's version when `_cat/plugins` can't be read |
| Open Distro | Static catalog of the Open Distro SQL plugin's documented functions (up to 1.13.2), filtered by the plugin's own version from `_cat/plugins` (not filtered when that can't be read); none without the plugin |

**Tested against real servers:** Elasticsearch 8.15.3, OpenSearch 2.17.1, Open Distro 1.13.3 and SolrCloud 9.10; every function offered was run on the server.

### Chroma

The console's request JSON (the `where` and `where_document` operators, the `include` values and the collection's settings) is offered from a **static catalog** of the keys Chroma's documentation describes; what only Chroma Cloud had (its `search` expressions, SPANN, sparse vectors and BM25, attached functions) isn't offered. Chroma lists none of them, and its `/version` is the API's (1.0.0 on every 1.x server), so nothing is filtered by the server's version. The keys were not run on a server.

### Qdrant

The console's query JSON (filter clauses and conditions, the Query API, recommendations, score formulas) is offered from a **static catalog** of the keys Qdrant's documentation describes, each marked with the release that brought it and filtered by the server's version. Qdrant lists none of them. Checked against a live 1.20.2 server only that the catalog loads and has the keys that release brings; the keys themselves were not run on the server, and the version filter has unit tests.

### Pinecone

The console's filter operators (`$eq`, `$in`, `$exists`, `$or`…) and the keys of its requests' JSON (`topK`, `score_by`…) are offered from a **static catalog**: Pinecone lists none. A unit test checks that it loads and has the main operators and keys; they were not run on a server.

### LanceDB

The functions are read from the console's own DataFusion context: its scalar, aggregate, window and table functions, with DataFusion's own documentation, plus LanceDB's `distance()`, `exact_distance()`, `cosine_distance()`, `inner_product()` and `fts()`.

### Faiss

The console's commands (`search`, `range_search`, `reconstruct`, `add`, `create`, `set`, `backup`…), each with the shape of its JSON body, from a **static catalog**: Faiss has no functions to list.

### Milvus

The functions and operators of its boolean expressions (the `filter` of queries and searches), the `count(*)` aggregate and the keys of its search requests are offered from a **static catalog**, filtered by the server's version, because Milvus lists none of them. Checked against a live 2.6.27 server only that the catalog loads, has `json_contains` and `ST_DWITHIN`, and offers `orderByFields` only from 3.0; the functions themselves were not run on the server, and the version filter has unit tests.

### Ahnlich and Ahnlich AI

The console's commands and the words they take (`ahnlich-cli`'s syntax: algorithms, models, `WHERE`, `SCHEMA`) are offered from a **static catalog**, one for the DB and one for the AI proxy: Ahnlich lists none of them. The catalog is checked only by unit tests (that it loads and has every command of the language); it wasn't run on the server.

### Weaviate

The console's GraphQL arguments, operators and fields (`where`, `nearVector`, `hybrid`, `bm25`, `groupBy`, `_additional`…) are offered from a **static catalog** filtered by the server's version, because Weaviate types them per collection in its schema and lists none of them. What the server's modules add is read from `GET /v1/meta`: each module's name, as a collection's `vectorizer` or `moduleConfig` names it, and the search arguments and `_additional` fields it brings (`nearText` with a vectorizer, `generate` with a generative module, `rerank` with a reranker…). The collections and their properties come from the connection's schema. Checked live on 1.41 that the catalog loads with the arguments and the server's modules; the keys themselves were not run on the server, and the version filter has unit tests.

### Pending items

| Engine | What is missing | Reason |
|---|---|---|
| Enterprise (gateway) connections | Every function | **Explicit pending item**: the gateway does not forward the `function_catalog` call yet, so the editor gets no list through it. Nothing is lost for direct connections. |
| Azure Cosmos DB | The user's functions | Each user-defined function belongs to one container and is called as `udf.<name>()`, so listing them takes one request per container. **Explicit pending item.** |
| Apache Phoenix | The user's functions | `SYSTEM."FUNCTION"`, where they are recorded, exists only when UDFs are enabled on the server. **Explicit pending item**: reading it when it is there. |
| Dameng | DM8's own functions that Oracle lacks | **Explicit pending item**: a catalog from the DM8 manual. Until then Dameng gets about 130 Oracle function names that DM8 is judged to document; that list isn't yet checked against the manual. |
| Db2 for i, Db2 for z/OS | Catalogs of their own | Their release numbering differs from Db2 LUW's, so the LUW list isn't filtered by version and may offer a name a given release lacks. **Explicit pending item.** |
| ODBC engines (Db2, MonetDB, Hive, Spark, Impala, Informix, GBase 8s, Teradata, Vertica, Exasol, Netezza, Altibase, CUBRID, SQL Anywhere, SAP ASE, Access, dBase, Dameng, and the generic presets other than SQL Server) | Live test | Their queries have unit tests only: the test machine has only SQL Server's ODBC driver, and Db2, MonetDB, Hive, Spark and Impala also need their `dbine-test-*` containers. **Explicit pending item.** |
| SAP HANA | Live test | No HANA test container. **Explicit pending item.** |
| Databricks, Snowflake, Amazon Athena | Live test | They need an account, a workspace or AWS credentials that the test machine doesn't have. **Explicit pending item.** |
| Amazon Redshift, KingbaseES, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, AlloyDB, Cloud SQL, Aurora PostgreSQL, Yellowbrick, Denodo, FerretDB, Amazon DocumentDB, Amazon Keyspaces, Amazon Neptune, SingleStore, Azure SQL / Synapse / Fabric | Live test | No container or emulator. **Explicit pending item.** |
| OceanBase, Manticore Search | Live test | Their test containers don't start (OceanBase "boot failed"; Manticore exits with "port 0 is out of range"). **Explicit pending item.** |
| Databend | Live test of the server path | No container or image on the test machine; its operator names were checked against its source instead. **Explicit pending item.** |
| Dremio over Flight SQL, Flight SQL over DataFusion | Live test | The Dremio test container doesn't expose Flight SQL's port (32010); there is no DataFusion server. **Explicit pending item.** |
| BigQuery, Cassandra | Live test of the user's functions | The BigQuery emulator has no `INFORMATION_SCHEMA.ROUTINES`, and the Cassandra containers have UDFs disabled. Unit tests cover them. **Explicit pending item.** |
| Databend, SingleStore, Manticore Search, GreptimeDB | Per-version filtering | Per-function versions could not be confirmed from the vendors' documentation, so the catalog describes the current release. **Explicit pending item.** |
| Oracle | Descriptions of the built-ins | `V$SQLFN_METADATA`'s description only repeats the function name, and the documented catalog carries none. |
| Fabric through a plain SQL Server connection | Exact function list | Edition 11 is shared by Synapse serverless and Fabric, and the two can't be told apart through that connection: it gets Synapse's list, so some functions are missing rather than wrong. |
| Power BI | Live test | No tenant or emulator: the `INFO.FUNCTIONS` read and the permissions it needs were checked against fixtures only. **Explicit pending item.** |
| ODBC engines | `UCASE`, `LCASE`, `IFNULL`, `DAYOFWEEK`, `CURDATE`… (ODBC escape-only names) | A bare call fails where the engine lacks the name, and inserting them as `{fn …}` escapes needs an escape flag in the contract. **Explicit pending item.** |

## Smarter SQL completion

What the editor writes from the database's structure
([`query-editor.md`](query-editor.md#smarter-sql-completion)) runs in the
editor, on every SQL and CQL engine: expanding `*`, the automatic aliases (not
in CQL, which has no table aliases), the `INSERT` and `UPDATE` column lists
(from the columns the explorer loads, which every engine gives), signature
help from the function catalog, and procedures after `EXEC` and `CALL` where
the catalog lists them. Two parts depend on the engine: the foreign keys
behind JOIN conditions, and the parameters of the user's routines.
`crates/dbine-drivers/tests/routine_parameters_support.rs` checks that every
SQL and CQL engine is named in this section.

### Foreign-key items

The JOIN conditions after `JOIN … ON` and the related tables first after
`JOIN` take the foreign keys from `Session::database_schema`, read once per
database and shared with the [jump by foreign key](#jump-by-foreign-key). They
are offered on the SQL and CQL engines listed there as having the jump,
**except Google BigQuery**: its metadata reads are billed (`Capabilities::billed_metadata`), so
DBine doesn't read a whole dataset's keys for completion. On the engines
without foreign keys (listed under [Engines without the jump](#engines-without-the-jump))
these two items don't appear; the rest of the completion works as everywhere.

### Column lists

The `INSERT` and `UPDATE` column lists leave out identity and computed
columns, told by the engine's auto-increment flag and the column's type text
(`GENERATED … AS IDENTITY`, `GENERATED ALWAYS AS (…)`, SQL Server's
`AS (…) PERSISTED`, `rowversion`). `timestamp` counts as server-made only
where it is a row version: on the engines with the `mssql` dialect (SQL
Server, Azure SQL, Synapse, Fabric, Babelfish) and on SAP ASE (Sybase). SAP
SQL Anywhere shares ASE's `sybase` dialect, but its `timestamp` is a date, so
the driver decides, not the dialect, and its `timestamp` columns stay in the
lists. Elsewhere `timestamp` is a date type.

### Procedures after `EXEC` and `CALL`

The procedure item follows the keyword typed and the engine's dialect:
after `CALL`, and after `EXECUTE PROCEDURE` (Firebird, Informix), with
parentheses (`CALL p(a, b)`); after `EXEC` or `EXECUTE`, with T-SQL's named
arguments (`EXEC p @a = …, @b = … OUTPUT`) on the `mssql` and `sybase`
dialects and on `standard`, so SQL Server behind the generic ODBC preset gets
the form it takes. Oracle's `EXEC p(…)` is SQL*Plus's call, so there `EXEC`
takes parentheses. Where `EXECUTE` runs a prepared statement (PostgreSQL,
MySQL, Db2) or dynamic SQL (Snowflake), and after PostgreSQL's trigger
`EXECUTE PROCEDURE`, no procedure is offered.

### Routine parameters

`Session::routine_parameters` gives the parameters of one of the user's
functions or procedures, with their types, modes and defaults where the
engine records them. It reads only that routine, from the engine's own
catalog. Built-in functions use the function catalog's signature.

| Engine | Source | Procedures in the catalog |
|---|---|---|
| PostgreSQL, Amazon Aurora PostgreSQL, Cloud SQL para PostgreSQL, AlloyDB para PostgreSQL, TimescaleDB, YugabyteDB, CockroachDB, Greenplum, Greengage DB, Apache Cloudberry, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, KingbaseES, openGauss, Yellowbrick | `pg_proc`: `proallargtypes`, `proargmodes`, `proargnames` and `pronargdefaults`, one signature per overload. `OUT` and `TABLE` columns of a function are its result, not parameters; a procedure keeps its `OUT` parameters. The last `pronargdefaults` inputs are optional | Yes where the catalog has `prokind` (PostgreSQL 11 and later, and the variants built on it) |
| Amazon Aurora DSQL | `pg_proc`, as PostgreSQL | It has no procedures |
| Amazon Redshift | `pg_proc_info` (`proallargtypes`, `proargmodes`), with the type names from `pg_type`; `pg_proc` (inputs only) if that view can't be read. Defaults aren't recorded | Yes, from `pg_proc_info` |
| H2 (servidor PostgreSQL) | `INFORMATION_SCHEMA.PARAMETERS`, one signature per specific name; the routine's `DATA_TYPE` is a function's result | Yes: an alias of a method without a result |
| MySQL, MariaDB, Amazon Aurora MySQL, Cloud SQL para MySQL, OceanBase (MySQL), SingleStore | `information_schema.PARAMETERS` (`DTD_IDENTIFIER`, `PARAMETER_MODE`); ordinal 0 is a function's result. MySQL records no defaults | Yes |
| SQL Server (also the legacy-TLS driver), Azure SQL Database, Azure SQL Managed Instance, Azure Synapse, Microsoft Fabric Data Warehouse, Babelfish for PostgreSQL | `sys.all_parameters`: parameter 0 is the result, `OUTPUT` parameters are in/out. SQL Server records defaults only for CLR routines | Yes (`P`, `PC`) |
| Oracle, Oracle Autonomous Database | `ALL_ARGUMENTS` of the current schema, by `SUBPROGRAM_ID` (one signature per overload); position 0 is the result, `IN/OUT` is in/out, `DEFAULTED` marks optional parameters. A package member is found by its package, as the catalog names it | Yes, standalone and in packages |
| IBM Db2 (LUW) | `SYSCAT.ROUTINEPARMS` by specific name: `ROWTYPE` `P`, `O`, `B` are in, out and in/out, `C` the result; a `DEFAULT` makes it optional | Yes (`ROUTINETYPE = 'P'`) |
| MonetDB | `sys.args` of the routine (`inout = 0` is the result) | Yes (`sys.functions` type 2) |
| SQL Server through ODBC | `sys.all_parameters`, as SQL Server | Yes |
| Other ODBC engines with procedures (IBM Informix, GBase 8s, Teradata, Vertica, Exasol, IBM Netezza, Altibase, CUBRID, SAP SQL Anywhere, SAP ASE (Sybase), Dameng (DM), IBM Db2 for i (AS/400), IBM Db2 for z/OS, Mimer SQL, InterSystems IRIS, InterSystems Caché, NuoDB, and ODBC (genérico)) | `SQLProcedureColumns`: column types in, in/out, out and result; `COLUMN_DEF` makes a parameter optional. What the ODBC driver reports | Yes (`SQLProcedures`, `PROCEDURE_TYPE` 1) |
| Snowflake | `INFORMATION_SCHEMA.FUNCTIONS` or `PROCEDURES` (`ARGUMENT_SIGNATURE`, `DATA_TYPE`), one row per overload. Optional arguments aren't marked | Yes (`SHOW USER PROCEDURES IN DATABASE`) |
| Google BigQuery | The dataset's `INFORMATION_SCHEMA.PARAMETERS`, the routine bound as a query parameter (`IS_RESULT` is the result) | Yes (`PROCEDURE` routines) |
| Databricks SQL, Azure Databricks | The catalog's `information_schema.parameters` (`parameter_default` makes it optional), the result from `information_schema.routines` | Yes (`routine_type = 'PROCEDURE'`) |
| Google Cloud Spanner | `INFORMATION_SCHEMA.PARAMETERS` of the change streams' read functions, in the routine's schema. The emulator lacks the views and answers none, for good (the catalog's signature shows); any other failure is asked again later | It has no procedures |
| Firebird | `RDB$FUNCTION_ARGUMENTS` and `RDB$PROCEDURE_PARAMETERS` (inputs only: a procedure's outputs are its result columns), with `RDB$DEFAULT_SOURCE` for the optional ones. A package's routine is found by its package | Executable procedures as `Procedure`; selectable ones as table functions, since they go in `FROM` |
| SAP HANA | `SYS.FUNCTION_PARAMETERS` (`RETURN` is the result) and `SYS.PROCEDURE_PARAMETERS` (`IN`, `OUT`, `INOUT`, `HAS_DEFAULT_VALUE`) | Yes (`SYS.PROCEDURES`) |
| Apache Cassandra, ScyllaDB | The user function's `system_schema.functions` rows (`argument_names`, `argument_types`, `return_type`). User aggregates get none: CQL records only their argument types | No procedures in CQL |
| DuckDB, Archivos CSV / Parquet / JSON | The macro's `duckdb_functions()` row: names, and types where DuckDB knows them (a macro's are untyped). Defaults aren't marked | No procedures |
| ClickHouse, Timeplus Proton | The SQL function's `create_query` in `system.functions`: names only (its lambdas have no types). Proton shares the read and wasn't checked on a server | No procedures |
| Couchbase | The function's `system:functions` entry: names only. A function declared with `...` takes any arguments and has no signature | No procedures |
| Dremio | `sys.user_defined_functions`: the names of its argument list and whether each has a default; types aren't read | No procedures |

### Engines without routine parameters

They answer `Unsupported`, which the app reads as no parameters: signature
help shows the catalog's signature, read as parameters when it is written
`name type, …`.

- **SQLite, libSQL / Turso**: no stored routines; the application's
  functions have no parameter names.
- **Trino, Presto, Starburst, Amazon Athena**: their routine listing gives
  argument types only.
- **Apache Drill**: UDF signatures are listed by type.
- **Apache Phoenix**: pending, as for function completion (the user's
  functions aren't read yet). **Explicit pending item.**
- **Apache Calcite Avatica**: the server's JDBC function metadata
  (`getFunctionColumns`) isn't read yet. **Explicit pending item.**
- **ksqlDB**: Java UDFs; pending: `DESCRIBE FUNCTION` per function.
  **Explicit pending item.**
- **TDengine, Apache IoTDB, TimechoDB**: UDFs declare no parameters.
- **Azure Cosmos DB**: per-container JavaScript UDFs, not listed yet.
  **Explicit pending item.**
- **Amazon DynamoDB, Amazon Keyspaces**: no user routines.
- **Materialize**: no user functions.
- **CrateDB**: its catalog keeps argument types only.
- **RisingWave, Denodo**: pending: not checked whether their catalogs keep
  parameter names. **Explicit pending item.**
- **TiDB, StarRocks, VeloDB, Apache Doris, Manticore Search, GreptimeDB**:
  no stored routines with named parameters.
- **Databend**: its lambda UDFs record parameter names in
  `system.user_functions` (the function catalog already shows them), but
  `routine_parameters` doesn't read them yet. **Explicit pending item.**
- **OpenLink Virtuoso, Actian Ingres, Progress OpenEdge, Actian Zen
  (Pervasive PSQL), SAP MaxDB**: their ODBC presets have never listed user
  routines in the function catalog (`functions: false`, a gap older than this
  completion), so the editor has no procedure to ask about; the driver would
  read their parameters through `SQLProcedureColumns`. **Explicit pending
  item**: listing their procedures.
- **OrientDB**: the function catalog already carries its database functions'
  parameter names (`OFunction.parameters`, untyped), which signature help
  shows whole; reading them as parameters, to highlight the current one, is an
  **explicit pending item**.
- **InfluxDB 1 (InfluxQL), InfluxDB 3 (SQL)**: no user routines callable from
  the query language.
- **LanceDB**: the console's DataFusion context has no user routines.
- **Apache Hive, Cloudera CDP (Hive por HTTP), Spark Thrift Server, Apache
  Kyuubi, Apache Impala, Microsoft Access, Archivos dBase (DBF)**: no stored
  routines with named parameters.
- **Ocient, SQream DB, HeavyDB (OmniSciDB), Machbase, Apache Ignite 2,
  Apache Ignite 3, Oracle NetSuite (SuiteAnalytics Connect)**: their ODBC
  presets list no procedures.
- **Arrow Flight SQL**: the server behind it varies; the editor shows the
  catalog's signature.
- **KDB+**: q has its own completion.

### Tested against real servers

`tests/functions.rs` in each driver crate touched has a live test
(`#[ignore]`) that creates a function and, where the engine has them, a
procedure, reads both through their catalog entries and drops them before
asserting.

- **Run:** PostgreSQL, and Aurora DSQL's test against the same
  `dbine-test-postgres` container; CockroachDB 26.3 (which spells `integer`
  `bigint`, and its result `int8`); SQL Server (also the routine reads under
  another session's open DDL), MySQL, MariaDB and Oracle (both of its tests:
  the catalog and the routine parameters, package members included); SQL
  Server behind the generic ODBC preset; ClickHouse; DuckDB in memory; H2 2.1
  (a procedure alias in the catalog and a function alias's parameters); and
  the Spanner emulator (no routine views: `Unsupported`).
- **Written but not run:** YugabyteDB, Babelfish, Cassandra and
  ScyllaDB, Couchbase and Dremio, and the Db2 test in
  `crates/drivers/odbc/tests/db2.rs`. **Explicit pending item**: run them
  against their `dbine-test-*` containers.
- **Unit tests only**, with no server available: Amazon Redshift, Snowflake,
  Google BigQuery, Databricks, Google Cloud Spanner itself, SAP HANA, Firebird,
  MonetDB, SingleStore and OceanBase. **Explicit pending item**: run their
  live tests when a server is available.

## Vectors

Vectors (embeddings) are described in [`vectors.md`](vectors.md). The driver marks `Capabilities::vectors`; the contract is `ResultColumn::vector`, `IndexDef::vector`, `IndexUsage::vector`, `DesignerSpec::vector_indexes` and the `*_script_typed` methods.

**Engines that have vectors:** PostgreSQL with pgvector and its family (TimescaleDB, AlloyDB, Cloud SQL, Amazon Aurora PostgreSQL, Supabase, Neon, EDB Postgres Advanced Server, Fujitsu Enterprise Postgres, YugabyteDB, openGauss, Greenplum, Apache Cloudberry, Greengage, KingbaseES), CockroachDB, CrateDB, RisingWave; MySQL 9, MariaDB, TiDB, OceanBase, SingleStore, Apache Doris / VeloDB, StarRocks, GreptimeDB, Manticore Search, Databend; SQL Server 2025 and Azure SQL, Oracle 23ai / 26ai, SAP HANA Cloud, IBM Db2 LUW 12.1.2+; Elasticsearch, OpenSearch, Open Distro, Solr; Qdrant, Chroma, Pinecone, LanceDB, Faiss, Milvus, Ahnlich, Weaviate, HelixDB; Redis, Valkey, Dragonfly; Cassandra, ScyllaDB, DataStax Astra DB; MongoDB, Amazon DocumentDB, FerretDB, Azure Cosmos DB (NoSQL and MongoDB vCore), Couchbase; libSQL / Turso, SQLite (files libSQL wrote), DuckDB, ClickHouse, Timeplus; BigQuery, Cloud Spanner, Snowflake, Neo4j, Memgraph, Arrow Flight SQL (what the engine behind it sends).

**Tested against real servers** (`dbine-test-*` containers or a local server): PostgreSQL 17 with pgvector, YugabyteDB, openGauss, CrateDB, RisingWave, MySQL 9.7, MariaDB 11.8, TiDB 8.5 (the type), GreptimeDB 1.2, Manticore 29.9, OceanBase 4.4, IBM Db2 12.1.5, SQL Server (2019 for the TDS handshake, 2025 for vectors), Oracle 23.26, Elasticsearch 7.17 / 8.15 / 9.2 / 9.5, OpenSearch 2.17 / 2.18 / 2.19 / 3.10, Open Distro 1.13, Solr 9.10 (standalone and SolrCloud), Qdrant 1.20, Chroma 1.4.4 (its own server, with and without a token proxy), Pinecone Local (the vector indexes, the console and the operations), LanceDB 0.41 (Lance 14, on a local folder), Faiss (faiss-cpu 1.16.0, in both directions: the same search results, and identical files when DBine writes what Faiss writes; live migrations with pgvector, both ways), Milvus 2.6.27 (the stable 2.6; checked on 3.0.6), Ahnlich (`ahnlich-db`, latest image: its server, its authentication over TLS and live migrations from and to pgvector; the AI proxy, which has no vectors of its own, with `all-minilm-l6-v2`), Weaviate 1.41 (one node; named and multi-vectors, HNSW, flat and dynamic indexes, tenants, and a migration from pgvector and back), HelixDB v0.0.19 (in memory; vector indexes, native searches, and a migration from pgvector and back; Helix Cloud is untested, with no account, and follows the documentation only), Redis 8.10, Valkey 9.1, Dragonfly 2.0, Cassandra 5.0, ScyllaDB 2026.3 (index creation and options), MongoDB (Atlas Local), FerretDB 2, Cosmos DB (emulator, `diskANN`), Couchbase 8.0, libSQL (`sqld` 0.24), SQLite, DuckDB with `vss`, ClickHouse 25.3 and 26.9, BigQuery and Spanner (emulators; BigQuery's vector indexes are not in the emulator), Neo4j 5.26 and 2025.10.1 Enterprise, Memgraph, Flight SQL over DuckDB. CockroachDB passed live in an earlier round, and a migration into it that creates a vector index on `VECTOR(3072)` in this one; its latest changes (refusals, static functions, streamed results) are unit tests.

**Unit tests only, following the vendor's documentation:** Chroma Cloud (reading an existing collection's SPANN index and sparse vectors), AlloyDB (ScaNN and IVF), Azure `pg_diskann`, Cloud SQL, Aurora, Supabase, Neon, EDB, Fujitsu, KingbaseES, Greenplum, Cloudberry and Greengage (the available images don't ship pgvector), Yellowbrick, SingleStore, Apache Doris, StarRocks, Databend, TiDB's vector index (it needs TiFlash), Azure SQL, SAP HANA Cloud, Snowflake, DataStax Astra DB, Amazon DocumentDB, Cosmos DB for MongoDB vCore (its `cosmosSearch` code ran live on FerretDB), Amazon Keyspaces' conversion, Turso cloud, ClickHouse before 25.3, Elasticsearch 7.x before 7.17 and 8.0–8.11, OpenSearch 1.x and 2.0–2.16 (and its IVF, Faiss PQ, `mode` and `compression_level`), Solr 9.4 above 1024 dimensions, Oracle HNSW over binary vectors (the test instance has no vector memory pool; IVF ran instead), LanceDB Cloud, LanceDB Enterprise and LanceDB on object storage (`s3://`, `gs://`, `az://`), Redis Stack 7 and Redis 8.0–8.3, ScyllaDB ANN queries (they need ScyllaDB's separate Vector Store service) and Cassandra's SAI graph settings (they need a server option the test container doesn't set).

**Pinecone** was never run against the real service. Its live tests use Pinecone Local, the official emulator, which reached end of life on 2026-10-07, speaks API 2025-01 and accepts any key. The rest follows Pinecone's OpenAPI specs (2026-04 and 2026-07), run with Prism and an in-crate stand-in: authentication, the 2026-04 response shapes, `fetch_by_metadata`, the namespaces API, hybrid search, BYOC, hosted models, collections, backups, imports, document indexes, namespace aliases and conversion. A serverless index is eventually consistent, so a read right after a write may not see it. CI runs Pinecone Local and Prism containers.

### Engines without vectors

| Engine | What is missing | Reason |
|---|---|---|
| Amazon Redshift, Materialize, H2, Denodo, Yellowbrick | Vector type and vector index | The engine has no vector type. A table with vector columns converted from pgvector arrives as an array of numbers, reported as approximated, and its vector indexes are left out with the reason. |
| Amazon Aurora DSQL | Vector type and vector index | Aurora DSQL has no vector type and loads no extensions. |
| Amazon Aurora MySQL | Vector type and vector index | Its MySQL 8 has no vector type. |
| Cloud SQL for MySQL | Vector type and vector index | **Explicit pending item.** Its embeddings (`VECTOR(n) USING VARBINARY`, `string_to_vector`, `CREATE VECTOR INDEX … USING SCANN`) are cloud-only with no emulator to test against, and the catalog reports the column as `varbinary`, which can't be told from other binary data. |
| MySQL HeatWave | Vector store and `DISTANCE()` | Features of HeatWave only, so there is nothing to talk to on a MySQL server. **Explicit pending item** for HeatWave itself. |
| MySQL 9 Community | Vector index | MySQL Community has no vector index (HeatWave only). A script or conversion writes a `--` note and the table is created. |
| SQL Server 2022 and earlier, `sqlserver_legacy` | Vector type and vector index | The `vector` type is new in SQL Server 2025 and Azure SQL. The designer offers it on every version and an older server refuses it at `CREATE`, saying which release has it. |
| Fabric Warehouse, Babelfish (TDS) | Vector type and vector index | No vector type. A vector converted into them becomes JSON text or an array of numbers (reported as approximated) and its index is left out. |
| Firebird, Db2 for i, Db2 for z/OS, Informix, Teradata, Vertica, Netezza, Exasol, SAP ASE, SQL Anywhere, Spark and Hive over ODBC, Access, Altibase, CUBRID, generic ODBC | Vector type and vector index | None of them has a native vector column type. Schema conversion takes a vector as a list of numbers (JSON text) with a warning and leaves vector indexes out with the reason. Db2 for i and z/OS also take vectors as a list of numbers. |
| IBM Db2 LUW 12.1.2+ | Vector index | Db2 12.1.2 has no vector indexes. |
| IBM Db2 LUW 12.1.2+ | Comparing vectors; editing a row of a table without a primary key by its vector | Db2 can't compare vectors (`SQL0401N`). |
| IBM Db2 LUW 12.1.2+ | Marking a vector built in the query | Db2's CLI describes vectors as text; only a table's columns are found in `SYSCAT.COLUMNS`. |
| Snowflake | Vector index | Snowflake has no vector indexes: the similarity functions scan the table. A vector index from another engine is left out with the reason. |
| Timeplus Proton | Vector index and `bfloat16` | Proton has distance functions (`cosine_distance`, `l2_distance`…) but no vector index. |
| Amazon Keyspaces | Vector type and vector index | Keyspaces has no vector type. A vector becomes `list<…>` and the index is left out. |
| Valkey, Dragonfly | Vector sets | Only Redis 8 has vector sets. Valkey and Dragonfly vectors live in hash fields and JSON documents, indexed by `FT.CREATE`. |
| CouchDB | Vector type and vector index | Mango and Nouveau are full-text; there is no vector search. |
| DynamoDB | Vector type and vector index | DynamoDB has no vector search of its own: it goes through OpenSearch zero-ETL or S3 Vectors, which are separate services. |
| etcd | Vector type and vector index | A key-value store, with no vector type or index. |
| Databricks, Azure Databricks | Vector type and vector index | Databricks' vector search indexes belong to a separate service (Mosaic AI Vector Search), not to SQL DDL. Its `vector_search()` function runs as an ordinary query (the assistant always asks approval for it) and its arrays show as arrays. |
| Trino, Starburst, Amazon Athena | Vector type and vector index | They have no vector type or index (documented behavior). Their array similarity functions run as ordinary queries. |
| Presto | Vector type and vector index | No vector type or index is documented. Its function list includes `create_vector_index(array(double))`, which DBine doesn't drive: it runs, if typed, as an ordinary function call. |
| Apache Spark, Hive, Cloudera, Impala, Kyuubi (and Spark / Hive over ODBC) | Vector type and vector index | They have no native vector column type (documented behavior); arrays stay arrays. |
| Dremio | Vector type, index and similarity functions | Dremio has no vector type, vector index or similarity functions (documented behavior). |
| Apache Drill | Vector type and vector index | Drill has no vector type. Its `cosine_distance` is a string-similarity function, not a vector one. |
| InfluxDB 1, 2 | Vector type and vector index | They have no vector type. |
| InfluxDB 3 | Vector type and vector index | No vector type; its DataFusion engine has `array_distance` on lists, which runs as an ordinary query. |
| IoTDB / TimechoDB | Vector type and vector index | IoTDB's `VECTOR` is an aligned time series, not embeddings; DBine treats it as an ordinary type. |
| TDengine | Vector type and vector index | TDengine has no vector type. |
| ksqlDB | Vector type and vector index | ksqlDB has no vector type. |
| Apache Phoenix / Avatica | Vector type and vector index | Phoenix has no vector type. |
| kdb+ | Vector type and vector index | q "vectors" are lists, not embeddings. KDB.AI is a separate product. |
| OrientDB | Vector index | OrientDB 3.2 has no vector index (documented behavior). |
| Power BI | Vector type and vector index | Power BI models are DAX models with no vectors. |
| Amazon Neptune | Vector index; a vector's dimension | Neptune has no user-defined indexes, so no vector index can give a vector its dimension: a vector converted into Neptune loses it and arrives as a float list, and the index is left out.
| SQLite (the engine) | Creating and using vector indexes; sqlite-vec | `libsql_vector_idx` belongs to libSQL. sqlite-vec is a loadable extension and DBine never loads SQLite extensions: `vec0` tables show as virtual tables that can't be read. |

### Pending items and limits

| Engine | What is missing | Reason |
|---|---|---|
| PostgreSQL family | `bit(n)` as a vector column | Plain bit strings exist without pgvector, so DBine can't tell a binary vector from one. It reads and writes as a bit string; only the index is a vector index. A `bit(n)` searched by a Hamming or Jaccard index converts to other engines as a binary vector, and a transfer into such a vector column (libSQL, MongoDB, Oracle) gets its bits, one 0 or 1 per dimension. |
| PostgreSQL family, connections on the simple query protocol | Marking vector columns | The simple protocol carries no column types. Cells are still whole JSON arrays. |
| RisingWave | Marking computed or renamed vector columns and results streamed to an export | RisingWave can't describe a result with a vector column; DBine marks them from the tables the query reads. |
| CockroachDB, RisingWave | Vector indexes on bit strings and sparse vectors | The engines index only their `VECTOR` type. |
| CockroachDB | `sparsevec`, L1, Hamming and Jaccard distances | C-SPANN lacks them; they are refused with the reason. |
| CrateDB | Loading vectors a source of another family sends as text; `sparsevec`; vectors without a dimension | CrateDB doesn't cast text to a vector and has no sparse type. **Explicit pending item** for the text loads. |
| YugabyteDB | Indexing `halfvec` and `sparsevec`; IVFFlat | `ybhnsw` indexes `vector` columns only and YugabyteDB has no IVFFlat. |
| Doris, StarRocks | Vector index on AGGREGATE KEY tables | The engine builds vector indexes only on DUPLICATE KEY tables (and PRIMARY KEY in StarRocks). |
| TiDB | Vector index without a TiFlash replica | TiDB's vector index lives in TiFlash; the server answers error 8200 without one. |
| Doris, StarRocks, Databend, SingleStore | Live test | **Explicit pending item.** Doris and StarRocks need several GB of disk and their live tests are written but not run; Databend has no image on the test machine; SingleStore has no image (it needs a license key). |
| MariaDB | Marking the columns of a `UNION` | A `UNION`'s columns carry no table on the wire; they are marked only when they are `VEC_FromText` aliases. |
| Manticore | Marking an array for a string or JSON attribute typed only by a result | The wire calls every text column `string`; only the describe's types tell. |
| SQL Server | Marking `float16` vectors in ad-hoc queries | The TDS vector feature carries float32 only; browsing a table marks them. |
| SQL Server 2025 | Inserting, updating or deleting in a table with a vector index; creating one without `PREVIEW_FEATURES` | A SQL Server 2025 rule; the script says both before the index. |
| SQL Server | Disabling or rebuilding a vector index | Msg 42250: the engine can't. |
| Oracle | HNSW without the vector memory pool | HNSW needs `VECTOR_MEMORY_SIZE` above 0. |
| SAP HANA Cloud, Snowflake, Azure SQL | Live test | No instance or account on the test machine. **Explicit pending item.** |
| Elasticsearch | Quantization, `bbq_*`, `rescore_vector`, `bfloat16` checked against the server's version | Written as given, without a check of the version. **Explicit pending item.** |
| Elasticsearch 9.2+ | Vectors in `_source`; `bfloat16` vectors under a cosine index read back exactly | The server leaves vectors out unless asked; DBine's browse and transfers ask, and the console explains how for a typed request. A `bfloat16` vector under a cosine index is stored normalized and comes back with bfloat16's error. |
| Elasticsearch, OpenSearch | Changing or dropping the vector index of an existing field | It needs a reindex; sync only warns. |
| OpenSearch | Designing IVF; L1 and L∞ on 3.x | IVF needs a trained model; a `model_id` index is read and written as it is. L1 and L∞ exist only in NMSLIB, which OpenSearch 3.0 and later don't use for new indexes: DBine refuses such an index on 3.x before sending it, but the designer and conversions still offer and keep them, since neither knows the server's version. |
| Open Distro | Per-field distance and HNSW parameters; byte or binary vectors | The k-NN plugin keeps them in the index's settings, fixed at creation, and has float vectors only: a conversion from OpenSearch makes byte and binary vectors floats, leaves out a binary vector's Hamming index, and leaves out the index of a second vector field searched differently from the first. |
| Solr | Vectors past 1024 dimensions before 9.5; `BYTE` values outside -128..127 or with a fraction | 9.5 and later take more; 9.4 needs `SchemaCodecFactory` in `solrconfig.xml`; 9.0–9.3 can't. Solr truncates `1.5` to `1` and wraps `200` to `-56` without a word, so scripts that know the types refuse such values. |
| Redis, Valkey, Dragonfly | Search indexes outside database 0; RediSearch before 2.8 settings | Redis 8 and Dragonfly create them in database 0 only; RediSearch before 2.8 doesn't report a vector field's settings. |
| Redis | Changing a vector set's quantization from the grid | The quantization isn't part of the column type; Redis refuses a mismatch with an error. |
| ScyllaDB | Vector indexes in keyspaces without tablets | ScyllaDB creates them only on tablets and a keyspace can't switch afterwards. |
| Cassandra | SAI graph settings | They need `cassandra.sai.vector.allow_custom_parameters`; DBine keeps but doesn't offer them. |
| MongoDB | Indexes without mongot; hiding a vector search index; other engines' binary vectors as packed BinData | MongoDB 7 and servers without mongot have no search indexes; vector search indexes can't be hidden. Binary vectors from other engines (pgvector's `bit(n)`) arrive as arrays of 0 and 1, which a Euclidean `vectorSearch` index finds; BinData bit vectors are kept only between MongoDB databases. |
| DocumentDB, FerretDB | BinData vectors; filter fields and compression (DocumentDB); `vector-diskann` (FerretDB 2.7) | Their vector indexes search arrays only, so int8 and bit vectors converted into them become arrays of numbers; DocumentDB's index takes one field, no filter fields and no compression; FerretDB 2.7 doesn't have DiskANN. |
| Cosmos DB for NoSQL | Changing the vector policy of a container; the distance read back from the emulator | The policy is fixed at creation; the emulator doesn't report it. |
| Couchbase | Big-endian base64 vectors; creating Search vector indexes in the designer | Shown as the index's expression; Search indexes are made by sync, clone and compare through the Search service's REST API. |
| DuckDB | Indexing `DOUBLE[n]`; downloading `vss`; an HNSW index's `M` and `ef_construction` in a DuckDB 1.5 file | The `vss` extension indexes `FLOAT[n]` only; DBine never downloads it while opening a file. DuckDB 1.5 lists an HNSW index without its `WITH (…)` clause: its distance comes from vss's `pragma_hnsw_index_info()`, which has no `M` or `ef_construction`. |
| ClickHouse | Marking `Array(Float64)` in arbitrary results; `dotProduct` before 26.4 | A result has no index context; `dotProduct` came in 26.4, and on 26.4–26.9 its index search ranks wrong without rescoring (a ClickHouse bug fixed in 26.10). |
| libSQL | Hamming and Jaccard distances; L2 on 1-bit vectors | libSQL indexes with cosine or L2 only, and measures 1-bit vectors by cosine, which on them counts the bits that differ: the Hamming distance (checked on `sqld` 0.24.33). A Hamming index converted into libSQL becomes a cosine one, said in the report; a Jaccard one has no equal and is left out. |
| BigQuery | Vector index live test; NULL arrays | The emulator has no vector indexes; BigQuery arrays can't hold or be NULL. |
| Spanner | Marking the dimension of result columns | Results carry no `vector_length`. |
| Neo4j | Vectors from other engines as the native `VECTOR` type; marking a vector inside a browsed node | They load as `LIST<FLOAT>`, which indexes take; table browsing shows whole nodes. |
| Qdrant | Changing the vectors of a collection that exists (adding or removing one, its size, distance, datatype or multivector setting) | Qdrant 1.20 rejects or silently ignores them in `PATCH /collections/<name>`: the collection has to be created again and its points loaded again. The sync warns. |
| Qdrant | Vector elements other than `float32`, `float16` and `uint8` | Qdrant stores no others: a `float64`, `int8` or bit vector from another engine is stored as `float32`, and the script and the schema conversion say so (a loss only for `float64` and `int32`). A Hamming index over bits becomes `Manhattan` (the same distance on 0 and 1); a Jaccard one is left out. |
| Qdrant | Typed payload fields and keys other than the point id, in schema conversion | Qdrant has no payload schema, and its only key is the point id (an unsigned integer or a UUID). A converted table keeps a type only on its indexed fields (the report lists the others), and a key that isn't one integer or UUID column stays in the payload, indexed: each point gets a new UUID when copied, so copying again duplicates the points. |
| Qdrant | Multivectors in other engines | No other engine has several vectors per point: schema conversion takes a multivector out as JSON (a list of lists) and leaves its index out, said. |
| Qdrant | The dimension of sparse vectors coming back to pgvector or Oracle from an empty collection | Qdrant keeps none. A column the migration creates takes the dimension of the highest index in the data (`sparsevec(10)` for index 9, `VECTOR(10, FLOAT32, SPARSE)`), so pgvector's and Oracle's distances work between rows; a column that was already there keeps its own. An empty collection has no index to take it from: the column stays without a dimension (the run says so), and the rows copied into it later each get the smallest one that holds them. |
| Qdrant | The stored values of a vector without an index, and of Cosine vectors | A vector without an index becomes Euclid (l2) with the default HNSW, because Qdrant needs a distance per vector and Euclid stores values as they arrive. With Cosine, Qdrant stores each vector normalized to length 1: results are the same, but stored values change for vectors that weren't length 1 (the plan warns). |
| Qdrant | Types of payload fields without a payload index | Qdrant keeps no type for them; in SQL their type comes from the values (a timestamp may come back as text). |
| Qdrant, Pinecone, Chroma, Milvus, Elasticsearch, OpenSearch | Test data and masking of sparse vectors | Each gets sparse vectors in its own text ([`vectors.md`](vectors.md#test-data)). Run live on Qdrant; on the others, checked against each driver's insert script. A subset masks a value in the target engine's text: one in another engine's text (a Qdrant vector going into Milvus, say) doesn't read as it and is masked to NULL, never kept. OpenSearch's keys are read as token ids, as its documentation writes them: a map of words there is masked to NULL. |
| Qdrant | Marking a multivector as a vector | **Explicit pending item.** A point's several vectors show as JSON text (a list of lists), not as one vector with a dimension badge. |
| Chroma | Several vectors per record | Chroma keeps one embedding per record. Schema conversion takes the dense vector with a vector index (else the first) as the embedding and leaves the others in the metadata as lists of numbers, with no index or similarity search; the plan warns. A table without a dense vector can't be loaded into Chroma. |
| Chroma | Vector elements other than `float32`; quantization | Chroma stores `float32`: a `float64` or `int32` vector loses precision (said), bits become 0 and 1 and a source that searched them by Hamming gets `l2`, which on 0 and 1 counts the bits that differ. Chroma doesn't quantize from its API. |
| Chroma | Distances other than `cosine`, `l2` and `ip`; the stored values of a vector without an index | Another distance leaves the index out, said. A vector without an index gets `l2` (Chroma's default), which stores the values as they arrive; with `cosine`, Chroma keeps its embeddings normalized and returns them with float32 rounding, so a copy never matches its source to the last digit. |
| Chroma | Typed, nested metadata and keys other than the record id in schema conversion | Chroma's metadata is flat (text, integer, float, boolean or a list of one of them) and its only key is the record id (text). A JSON object becomes its text, a NULL is a key left out, dates and times go as text (Chroma's `$gt` and `$lt` are for numbers), and a key that isn't one column stays in the metadata with a new UUID per record when copied, so copying again duplicates the records. |
| Chroma | Sparse vectors, SPANN and the hybrid search (`search`) | Only Chroma Cloud had them, and it is shutting down: DBine doesn't offer or write them, and only reads an existing collection's SPANN index and sparse vectors (untested on Chroma Cloud). Chroma's own server refuses sparse vectors and makes a SPANN configuration HNSW; `indexing_status` is shown only where the server reports it. |
| Chroma | A whole-collection `DELETE` typed in the console, on Chroma's own server | A bug seen on Chroma 1.4.4: deleting a whole collection or database leaves its list-valued metadata orphaned, and records of other collections made later inherit it. On a local server, DBine's own drops first delete the records that hold a list (after reading the collection's metadata), then the collection, and drop nothing if that fails; a hand-written `DELETE /collections/<name>` is sent as written. The fix is Chroma's. |
| Pinecone | Document indexes, backups, backup schedules, imports, collections, namespace aliases and conversion against the real service | Pinecone Local has no API 2026-07, backups, schedules, imports, collections or namespaces API, and no real project was available: their requests are checked against Pinecone's OpenAPI specs and an in-crate stand-in. **Explicit pending item.** |
| Pinecone | Hosted embedding models and BYOC indexes against the real service | Same reason: only the shape of their requests and answers was checked. **Explicit pending item.** |
| Pinecone | Metadata types | Pinecone keeps no schema for the metadata: a key's type is what a sample of the records shows (text, number, boolean or a list of texts, the only list it keeps). |
| Pinecone | More than one dense vector, or more than one sparse vector, in a vector index | A vector index holds one dense and at most one sparse vector. A table with more goes into a document index (API 2026-07), each vector a field with its own metric; a vector without a dimension, or past 20,000, stays in the metadata as its JSON text. |
| Pinecone | Vector indexes other than a metric; elements other than `float32` | Pinecone picks the algorithm and takes `cosine`, `euclidean` or `dotproduct`: HNSW parameters, quantization, L1 and Jaccard are left out, said. It stores `float32`: a `float64`, `int8` or bit vector is stored as `float32`, said. |
| LanceDB | The L1 and Jaccard distances; sparse vectors and their indexes | LanceDB's vector indexes search by L2, cosine, dot (inner product) and Hamming, and its vector columns are fixed-size lists: there is no sparse type. A conversion leaves the index out, or keeps a sparse vector as its source's text, and says so. |
| LanceDB | An index on a vector without a fixed dimension | LanceDB indexes only a fixed-size list (`FLOAT[n]`, `FLOAT16[n]`, `DOUBLE[n]`, `UTINYINT[n]`): a vector without a dimension becomes a plain list and its index is left out, said. |
| LanceDB | Vector elements other than float32, float16, float64 and unsigned bytes | LanceDB stores no others: bfloat16 and 8- and 32-bit integers become `FLOAT[n]` or `DOUBLE[n]`, which hold their values exactly, and bits become bytes of 0 and 1, whose Hamming distance is the bits' own. |
| LanceDB | LanceDB Cloud, LanceDB Enterprise and object storage (`s3://`, `gs://`, `az://`) | **Explicit pending item.** The test setup has no LanceDB Cloud or Enterprise account and no cloud bucket, so these connections run the same library code paths the local tests cover but haven't been run against the real services. The tests run on a local folder, against the real library. |
| Faiss | Sparse vectors, vectors without a dimension, and more than one vector per record | A Faiss index holds one fixed-dimension vector per id. A migration keeps the first vector index's vector; any other stays a field, as a list of numbers, said. |
| Faiss | Vector elements other than float32 and bits | Faiss stores float32 (and bits, in binary indexes): float64 and int32 lose precision, said; float16, bfloat16, int8 and uint8 values are kept. |
| Faiss | Cosine as a metric of its own | Faiss has none: cosine becomes the inner product, which ranks the same on normalized vectors. DBine doesn't normalize them, and says so. |
| Faiss | PreTransform, OPQ and PCA, LSH, Refine, NSG, FastScan, RaBitQ, Panorama and IVF with on-disk lists | **Explicit pending item.** DBine's reader doesn't implement their file layouts: it refuses the index, naming the class, rather than guess. |
| Faiss | Removing vectors from an HNSW, from an IVF with an Array direct map and from an IDMap over an IVF; changing a vector in an HNSW; ids on an index without an IDMap | Faiss's own rules: it corrupts its ids when asked to remove from them, and an HNSW graph can't take a changed vector. DBine refuses the command. |
| Faiss | An HNSW as good as Faiss's | DBine's recall on inner-product data measured 0.89, against 0.93 to 0.98 in Faiss: the graph build differs slightly. **Explicit pending item.** |
| Faiss | Exact vectors from PQ and SQ | They store a code: what a read gives back is an approximation, and so does an export. |
| Faiss | An index larger than memory | **Explicit pending item.** DBine reads the whole file into memory, as `faiss.read_index` does, and a session keeps at most four indexes read. |
| Faiss | Fields in Parquet and LangChain's `.pkl` | A `.pkl` is never opened: unpickling runs code, and the health check reports it. Parquet isn't read; the DuckDB driver can read it. |
| Faiss | Grid filters, sort and aggregation; explain, monitor, sessions, processes and profiler; users, jobs, scheduler and transactions; dependencies; databases | Faiss is a library of vector indexes, not a server: it filters by values, sorts or groups nothing, and has no sessions, users, jobs or databases. Each section above says it. |
| Milvus | Changing a vector's dimension or element type in a collection that exists | Milvus's REST API has no request for it: the collection has to be created again and its entities loaded again. The sync warns and touches nothing. |
| Milvus | The `GPU_*` vector indexes | They are passed as written, but untested: Milvus builds them only on a server with a GPU, and the test server has none. **Explicit pending item.** |
| Milvus | Indexes and metrics outside the matrix per vector type (for example FLAT or IVF on `Int8Vector`, or `bm25` on a sparse vector that isn't a BM25 output) | Milvus 2.6.27 refuses to build, load or search them (each combination was tried live); the designer and the DDL refuse them first, with the reason. The matrix is in [`vectors.md`](vectors.md#milvus). |
| Milvus | An index on a JSON field with its own `json_cast_type` from a migration | Milvus asks for a path and a type that the source engines don't say, so a migration doesn't index a JSON field. In the designer, an index without `json_cast_type` gets `JSON` (every path), said. |
| Milvus | Geometry's SRID and coordinate transformation | Milvus stores geometry as WKT with no SRID, and DBine doesn't transform coordinates: distances stay in the source system's units, and the plan warns when the SRID isn't 4326. |
| Milvus | Dates without a time | Milvus has no such type: a date is a `Timestamptz` at its midnight UTC (`2024-01-31T00:00:00Z`). |
| Milvus | Vector elements other than `float32`, `float16`, `bfloat16`, `int8` and bits | Milvus has no others: a `float64` or `int32` vector is stored as `float32` (a loss, said; a `uint8`'s values fit). Binary vectors hold whole bytes, so bits whose count isn't a multiple of 8 become a `FloatVector` of 0 and 1. |
| Milvus | Vectors without a dimension | A dense Milvus vector declares its dimension, so one without it is stored as JSON. |
| Milvus | Sparse vectors with a negative value or a position at or above 4294967295 | Milvus takes neither. DBine refuses such a vector before sending it, and the migration plan warns. |
| Milvus | The dimension of sparse vectors coming back to pgvector or Oracle | Milvus keeps none. A column the migration creates takes the highest position in the source's data plus one; without data, the smallest dimension that holds each row, as for Qdrant. |
| Milvus | A function's output (BM25's sparse vector, for example) in transfers | The read can't hand it over, so a transfer leaves it out. |
| Milvus | Test data and masking of Milvus's binary vectors | **Explicit pending item.** Whether the generators write Milvus's binary format was not checked. |
| Milvus | Zilliz Cloud | **Explicit pending item.** It answers the same REST API v2 with an API key, but it was not tested against a Zilliz Cloud cluster, and it doesn't expose the management port (Monitor, processes, profiler and job history have only what the REST API gives). |
| Ahnlich | Vectors other than one dense `float32` per entry (sparse, several per entry, other element types) | The key is one `float32` vector and the protocol has no other vector type. In a migration, a source's other vectors become text fields with their numbers and other elements are stored as `float32`, said (a loss for `float64` and for `int32` past 2^24). |
| Ahnlich | Quantization, a distance per store, and L1, Hamming and Jaccard indexes | Ahnlich's indexes are `kdtree` (Euclidean) and `hnsw` (Euclidean, cosine, dot product), with no quantization, and each search names its own algorithm over the values as stored, never normalized. An index with another distance is left out and said; one without a distance gets `l2`, which is Ahnlich's HNSW default; a vector without an index gets none. |
| Ahnlich | Several entries with the same vector; entries without a vector | The vector is the entry's identity. In a migration, rows with the same vector become one entry (the last one copied), said; a key vector that can be null gets a warning, and the copy stops at the first row without one. |
| Ahnlich AI | Loading vectors from other engines as vectors | The proxy stores what its model makes of each key, and a vector made by another model can't be loaded as one: it stays a text field with its numbers, and its vector index is left out. |
| Ahnlich AI | Reading the key of a store made without `STOREORIGINAL` | The proxy keeps only the embedding, so the key can't be read back; Insert, Update, Upsert and the sync by rows are refused with that reason. Replace and plain loads work. |
| HelixDB | Vector search and index management in Cypher or SQL | They exist only in native queries (`vector_search_nodes`, `create_index`): Cypher and SQL have no syntax for them. |
| HelixDB | Vector elements other than `float32`; sparse vectors | A vector is a `float32` property, indexed by (label, property): a `float64`, integer or bit vector from another engine is stored as `float32`, and HelixDB has no sparse vectors, so their index is left out, said. |
| HelixDB | Inner product, Hamming and Jaccard distances; the index parameters | The distances are cosine, Euclidean and Manhattan: inner product becomes cosine (the same order for vectors of length 1), Hamming over bits becomes Manhattan, and Jaccard is left out, said. The index is HNSW with `m` 16 and `ef_construction` 200, fixed. |
| HelixDB | Several vector indexes on one vector | An index covers one vector with one distance, said. |
| Weaviate | Vector elements other than `float32` | Weaviate stores `float32` only: a `float64`, `int8`, `bfloat16` or bit vector from another engine is stored as `float32`, and the script and the schema conversion say so (a loss only for `float64` and `int32`; bits become 0 and 1, searched by Hamming). |
| Weaviate | Sparse vectors | Weaviate has none: its keyword search is BM25 on text. A sparse vector from another engine becomes text, said. |
| Weaviate | The dimensions of a collection without objects | Weaviate's schema holds no size: an index takes the size of its first vector. DBine reads the dimensions from the collection's first objects, so an empty collection's vector is shown as `vector` with no badge. |
| Weaviate | The stored values of a vector without an index | A vector without an index becomes `l2-squared` (Euclid) in a migration, because the values aren't assumed normalized and Weaviate's own default would be cosine; the designer's script, which has no source values to go by, leaves Weaviate's defaults (HNSW, cosine) and says so. |
| Weaviate | Several vectors per object in other engines | No other engine has them: schema conversion takes a multivector out as JSON (a list of lists), and its index is left out, said. |
| Weaviate | Marking a multivector as a vector | **Explicit pending item.** An object's several vectors show as JSON text (a list of lists), not as one vector with a dimension badge. |
| Weaviate | Free-form JSON properties in schema conversion | A Weaviate `object` declares its nested properties, so JSON from another engine becomes `text` with its JSON, said. |
| Redis, Valkey, Dragonfly | Applying schema sync of search indexes from downloaded drivers | **Explicit pending item**: downloaded Redis drivers get it once republished. |

## DBine Enterprise: when the company's access ends

A person whose access DBine Enterprise revokes (they leave the company) must
not keep anything of it on their machine. The client disconnects from the
company and deletes its local data, for every engine alike (the connections
are managed rows, ids `ent-…`, whatever driver they use).

**What ends the access, and what DBine does:**

| It happens | How DBine finds out | Result |
|---|---|---|
| The person signs out | the button | everything below, and the sign-in is forgotten |
| The server refuses the token | a 401 on any Enterprise call, the token renewal, the events stream or the gateway handshake | everything below |
| The server refuses the person | a 403 on the same calls, **confirmed** by asking the server again (a 403 can be about one thing only) | everything below |
| The company revokes the access | the notification `session.revoked` or `access.revoked` on the events stream | everything below, at once |
| Another person or server signs in on this machine | the sign-in | everything below, then the new sign-in |
| Company data from a session that ended without signing out | app start | everything below |
| The server cannot be reached for too long | see the grace below | everything below |

**What is deleted:** the managed connections and their saved queries,
migrations, contexts, query history, backup rows, lineage links and scheduled
tasks; the explorer cache of every kind (databases, objects, columns, lineage);
the stored results of those connections (they are never stored: this is a
second lock); the open sessions, tunnels, typed and cached secrets, function
catalogs and kept object lists; the cross-lineage index and what it resolved to
company connections; the gateway's drivers and streams; the token; the open
tabs on those connections, and the AI conversations that used them. The data of
every other connection is left as it is.

### When only part of the access ends

The company can take away less than everything: one grant, a profile, a
connection, or a group the person was in. Then the person keeps the rest, and
DBine forgets **exactly what was lost and nothing else**. Revocation matches
reality: lose database X or connection X, lose X; lose the user, lose
everything.

| What the person loses | What DBine deletes | What stays |
|---|---|---|
| A whole connection (`ent-<profile>`: its last grant, the profile or its connection deleted, a group that gave it) | that connection as in the full purge: sessions, tunnels, secrets, its row, saved queries, history, migrations, contexts, backups' rows, lineage links, scheduled tasks naming it, explorer and lineage cache, kept lists, index entries, stored results, tabs and AI conversations about it | every other company connection and everything of the person's own |
| Some databases of a connection (the person keeps others on it) | the sessions on them, their explorer and lineage cache (and the connection's list of databases, which can name them), saved queries, history, migrations, contexts and backups' rows of those databases, scheduled tasks naming them, kept object lists, tabs and AI conversations about them | the connection, its other databases, every other connection |
| Everything (user disabled or deleted, token refused, sign-out, another account) | the full purge above | nothing of the company |

How DBine finds out: the server sends `access.narrowed` on the events stream
(wire format in the server's docs/events.md): it lists each profile that lost
something, whole or by database, and DBine purges exactly that, within about
2 seconds of the revocation. The **catalog sync is the safety net**: each sync
compares the connections and databases it now gets with the ones DBine had
(kept in the managed rows, also across restarts, in the
`dbine.enterprise.databases` option) and purges what disappeared, so an event
that was missed or arrived while offline ends in the same purge at the next
sync: at most 60 seconds with a company session open, 10 minutes with none
(nothing is live then; only stored data waits), and at once when the window
comes back in front. Data of company connections that no catalog lists any
more (leftovers) goes in the same sync. Not covered by databases: lineage
links (a link from a source to a connection has no database); a scheduled task
is deleted with a database only when it names it explicitly.

**Validation.** The access is validated when the app starts, when its window
comes back in front, every minute while a company session is open and every ten
minutes otherwise (the catalog's sync is the call). A network failure is not a
revocation: the data stays and the connection shows as offline.

**Offline grace.** If the server cannot be reached, the company's data stays
only while the last *successful* validation is younger than 24 hours
(`OFFLINE_GRACE` in `src-tauri/src/enterprise/purge.rs`, a constant that can
become a company setting). Past that, everything is deleted the same way, and
the person is told. An installation that never validated (an older version)
has no grace.

After a purge the app shows the signed-out state and a notice: «Tu acceso a
DBine Enterprise terminó: se cerraron las conexiones de la empresa y se
borraron sus datos locales.»


## Vector search

"Find similar" and the search panel are described in [`vectors.md`](vectors.md#vector-search); the contract is `Driver::vector_search_spec` and `Driver::vector_search` ([`vectors.md`](vectors.md#vector-search-contract)). The driver only writes the engine's own query; the app runs it as any read, so the connection's read-only mode and approvals apply.

**Engines that have the search:** PostgreSQL with pgvector and its family, CockroachDB, CrateDB, RisingWave; MySQL 9, MariaDB, TiDB, OceanBase, SingleStore, Apache Doris, StarRocks, GreptimeDB, Databend, Manticore Search; SQL Server 2025 and Azure SQL, Oracle 23ai / 26ai, SAP HANA Cloud, IBM Db2 LUW 12.1.2+; Elasticsearch, OpenSearch, Open Distro, Solr; Qdrant, Chroma, Pinecone, LanceDB, Milvus, Ahnlich (the database and the AI proxy), Weaviate, Faiss; Redis, Valkey, Dragonfly; Cassandra, ScyllaDB, DataStax Astra DB; MongoDB with Atlas Vector Search, FerretDB, Azure Cosmos DB for MongoDB vCore, Amazon DocumentDB, Azure Cosmos DB for NoSQL, Couchbase; libSQL / Turso, DuckDB, Arrow Flight SQL over DuckDB (GizmoSQL), ClickHouse, Timeplus Proton; BigQuery, Cloud Spanner, Snowflake, Neo4j, Memgraph, HelixDB.

**Run against real servers** (each driver's `tests/vector_search.rs`, ignored by default; every test makes three rows near `[1,0,0]` and checks the order, the score column and its direction, a filter, a threshold and each metric the engine offers, and drops what it made): PostgreSQL 17 with pgvector, CockroachDB, CrateDB and RisingWave; MySQL 9.7.4, MariaDB 11.8.9, TiDB 8.5.3 (the distance functions), GreptimeDB 1.2.1, Manticore 29.9.0, Doris 4.1.3 and StarRocks 4.1.4; SQL Server 2025 RTM-CU11 (the plans show the vector index seek); Oracle 23ai / 26ai Free; Db2 12.1.5; Elasticsearch 7.17, 8.15.3 and 9.5.5 (the requests for 8.0 to 8.3 and 8.8 to 8.13 also run on an 8.x server, the second with a trial license), OpenSearch 2.17.1, 2.19.0 and 3.10.0, Open Distro 1.13.3; SolrCloud 9.10.1; Qdrant 1.20 (including hybrid search), Chroma, Pinecone Local, LanceDB (a local folder), Milvus 2.6.27 (including hybrid search), `ahnlich-db` and `ahnlich-ai` (latest images), Weaviate (single node, filters and hybrid search); Redis 8.10.3 (and an older Redis, which refuses the hybrid search up front), valkey-bundle 9.1.3, Dragonfly 2.0.0; Cassandra 5; MongoDB Atlas Local (vector and hybrid search) and FerretDB 2 (`cosmosSearch`); the Cosmos DB emulator (vnext-preview, `diskANN`); Couchbase Server Enterprise 8.0 (hyperscale index); `sqld` 0.24.33; DuckDB 2.0.0 (the plan uses the HNSW index, also with a filter); GizmoSQL with DuckDB 1.5.5; ClickHouse (latest image and 22.8) and Timeplus Proton; the BigQuery and Spanner emulators; Neo4j and Memgraph; HelixDB v0.0.19 (nodes and edges, each metric). Faiss runs against index files written by faiss-cpu 1.16.0, without a server, so its tests are not ignored.

**Unit tests only, following the vendor's documentation:** SingleStore, Databend, SAP HANA Cloud (there is no HANA Cloud image), Snowflake (no test account), BigQuery's `VECTOR_SEARCH` (the emulator has none: it runs the exact form), Azure SQL's `WITH APPROXIMATE` form, the pgvector siblings other than PostgreSQL itself (AlloyDB, Cloud SQL, Aurora, EDB, Fujitsu, KingbaseES, openGauss, Greenplum, Cloudberry, Greengage, TimescaleDB, YugabyteDB), TiDB's vector index (it needs TiFlash), Cosmos DB for MongoDB vCore and Amazon DocumentDB, Cosmos DB's hybrid search (the emulator has no full-text policy), ScyllaDB and Astra DB, the real Spanner and Pinecone services, and the server versions older than the ones above (their forms and refusals are checked by unit tests).

In the table, a cell that says "index's" means the search takes the metric from the column's vector index or its definition; the query can't choose it.

| Engine | Metrics the query can choose | Filters | Threshold | Hybrid (fusions; keywords field) | Sparse | Text by the server | Index used | Version notes | Tested |
|---|---|---|---|---|---|---|---|---|---|
| PostgreSQL and the pgvector family | cosine, L2, inner product, L1, Hamming, Jaccard | Yes (`WHERE`) | Yes | No | Yes (`sparsevec`) | No | `ORDER BY` the metric's operator expression, so an index built with that operator class serves it; another metric scans | Needs pgvector (or the compatible extension) installed | PostgreSQL 17 live; the siblings unit |
| CockroachDB | cosine, L2, inner product | Yes | Yes | No | No | No | `ORDER BY` the operator expression | Vectors are 25.2+ | Live |
| RisingWave | cosine, L2, inner product, L1 | Yes | Yes | No | No | No | `ORDER BY` the operator expression | | Live |
| CrateDB | index's (HNSW, Euclidean) | Yes | Yes (on the score) | No | No | No | `KNN_MATCH(column, vector, k)`, ordered by `_score` | | Live |
| MySQL 9 Community | cosine, L2, inner product, L1 | Yes | Yes | No | No | No | None: MySQL Community has no distance function, so the distance is computed in SQL over each vector's text and every row is scanned | | MySQL 9.7.4 live |
| MariaDB | L2, cosine | Yes | Yes | No | No | No | The vector index: with the index named in the request, `VEC_DISTANCE` (11.8+) measures as the index does; 11.7 and servers of unknown version use the index's metric's function. With grid filters the order skips the index | 11.7+ (11.4.5-3 Enterprise); older servers are refused with the release needed | 11.8.9 live |
| TiDB | cosine, L2, inner product, L1 | Yes | Yes | No | No | No | `VEC_*_DISTANCE`; the index serves cosine and L2, and only without a `WHERE` (NULL vectors are left out around the search) | Vectors are 8.4+ | 8.5.3 live; the index needs TiFlash (unit) |
| OceanBase | L2, cosine, inner product | Yes | Yes | No | No | No | `APPROXIMATE` makes the vector index serve the search; an inner-product index orders by the negative product | Vectors are 4.3.3+ | Live test written for 4.4; its run isn't recorded |
| SingleStore | inner product, L2 | Yes | Yes | No | No | No | `DOT_PRODUCT` / `EUCLIDEAN_DISTANCE` in the form its vector index serves | | Unit |
| Apache Doris | L2, inner product, cosine, L1 | Yes | Yes (as a range search) | No | No | No | `l2_distance_approximate` / `inner_product_approximate` use the ANN index; cosine and L1 are exact | Vectors are 4.0+ | 4.1.3 live |
| StarRocks | L2, cosine | Yes | Yes (as a range) | No | No | No | `approx_*` functions with the query vector first; the index serves only a range on the distance, so NULL vectors are left out around the search. Its L2 is squared: the result shows the distance itself | Vectors are 3.4+ | 4.1.4 live |
| GreptimeDB | L2, cosine, inner product | Yes | Yes | No | No | No | Exact distance functions; its squared L2 is shown as the distance | | 1.2.1 live |
| Databend | cosine, L2, L1, inner product | Yes | Yes | No | No | No | Distance functions over casts | | Unit |
| Manticore Search | index's (the column's KNN settings) | Yes | Yes (not with keywords) | RRF; no keywords field | No | Yes: `knn()` with the column's embedding model | The column's HNSW | | 29.9.0 live |
| SQL Server 2025, Azure SQL | cosine, L2, dot | Yes | Yes | No | No | No | `VECTOR_SEARCH` through the column's DiskANN index when the request names one of the metric searched; otherwise the exact `VECTOR_DISTANCE` (every row scanned) | SQL Server older than 2025 is refused with the release needed. SQL Server 2025 uses `TOP_N` (post-filtering: with grid filters the search is exact); Azure SQL uses `TOP (k) WITH APPROXIMATE` (filters applied while searching) | SQL Server 2025 live; Azure SQL unit |
| Oracle 23ai / 26ai | cosine, L2, squared L2, inner product, L1, Hamming, Jaccard | Yes | Yes | No | Yes | No | `VECTOR_DISTANCE` with `FETCH APPROX FIRST`: an HNSW or IVF index of the same distance serves it; without a metric, the index's | Autonomous Database included | 23.26 Free live (IVF index) |
| SAP HANA Cloud | cosine, L2 | Yes | Yes | No | No | No | `ORDER BY` the similarity function, the form an HNSW index of the same function serves | HANA on premises (no vectors) is refused with what is needed; `HALF_VECTOR` columns get a `HALF_VECTOR` query | Unit |
| IBM Db2 LUW | cosine, L2, squared L2, inner product, L1, Hamming | Yes | Yes | No | No | No | None: Db2 has no vector index; `VECTOR_DISTANCE` with `FETCH FIRST k ROWS` scans | 12.1.2+ | 12.1.5 live |
| Elasticsearch | index's (the mapping's similarity) | Yes (inside the `knn` section) | Yes (`min_score`) | RRF, weighted; no keywords field | No | No | The HNSW graph through the `knn` search; 7.x and 8.0 to 8.3 get an exact `script_score` search | 8.4+ `knn` section; 8.0 to 8.3 `_knn_search` (filters from 8.2; no threshold or hybrid there, so an exact search); 7.3 to 7.17 exact (`script_score`); RRF is an `rrf` retriever (8.14+) or the search's `rank` (8.8 to 8.13); weighted adds the scaled scores; 9.2+ returns the vectors in the hits | 7.17, 8.15.3, 9.5.5 live; 7.x before 7.17 and 8.0 to 8.11 unit |
| OpenSearch | index's | Yes (not before 2.4; the NMSLIB engine refuses them) | Yes | RRF (2.19+), weighted (2.10+, min-max normalized); no keywords field | No | No | The k-NN plugin's `knn` query; hybrid runs through a search pipeline sent with the request | Filters need 2.4+ (the Lucene engine; Faiss from 2.9); hybrid 2.10+; RRF 2.19+; older servers are refused with the version needed | 2.17.1, 2.19.0, 3.10.0 live; 1.x and 2.0 to 2.16 unit |
| Open Distro | index's | No | Yes | No | No | No | The `knn` query | | 1.13.3 live |
| Solr | field type's | Yes (`fq`) | Yes | No | No | No | `{!knn}` over a `DenseVectorField` | Dense vectors are 9.0+; filters apply while searching from 9.1; the threshold (`{!vectorSimilarity}`) is 9.7+; older servers are refused with the version needed | SolrCloud 9.10.1 live |
| Qdrant | collection's | Yes | Yes (not on a hybrid search) | RRF (weights with `alpha`); keywords field: a sparse vector (server BM25) or a payload field with a full-text index | Yes | Yes (server BM25 into a sparse vector) | The collection's index (Query API) | Query API 1.10+; server BM25 1.15.2+; weighted RRF 1.17+; BM25 on a full-text index 1.20+ | 1.20 live |
| Chroma | collection's | Yes (`ids` filter needs Chroma 1.0+) | No | No | No | No | The collection's index | | 1.4.4 live |
| Pinecone | index's | Yes (metadata) | No | No | Yes | No | The vector index, in the tab's namespace; up to 1,000 results | | Pinecone Local |
| LanceDB | L2, cosine, inner product, Hamming | Yes (before the search) | Yes (`upper_bound`) | No | No | No | `distance()` uses the index when the metric asked is the index's; otherwise it scans | | Live (local folder) |
| Milvus | cosine, L2, inner product, Hamming, Jaccard, BM25 (the field's index's) | Yes | Yes (`radius`, not on a hybrid search) | RRF, weighted (normalized); keywords field: the sparse field a BM25 function fills | Yes | Yes (BM25 into a sparse field; a text-embedding function into a dense one) | The field's index | BM25 2.5+; text embedding 2.6+; up to 16,384 results | 2.6.27 live |
| Ahnlich (database) | cosine, L2, inner product, `kdtree`, `hnsw` | Yes | No | No | No | No | The store's `kdtree` or `hnsw` index when the query's algorithm names it; the others scan | `hnsw` needs Ahnlich 0.2 | Latest image live |
| Ahnlich (AI proxy) | The same | Yes | No | No | No | Yes (a text; no vector) | As the database | As the database | Latest image live |
| Faiss | index's | No | Yes (`range_search`; a Hamming threshold keeps distances up to it) | No | No | No | The index as its class searches (Flat, HNSW, IVF, PQ, SQ), with the `nprobe` and `efSearch` set on it | | Index files written by faiss-cpu 1.16.0 (Flat L2 and IP, HNSW, IVF, binary), in CI |
| Weaviate | collection's | Yes (typed by the property; see the notes) | Yes (the largest distance; not on a hybrid search) | RRF (ranked), weighted (relative score); keywords field: a text property | No | Yes (`nearText`, the collection's vectorizer) | The collection's index | Named vectors 1.24+; `alphaParam` 1.36+ (`alpha` before); up to 10,000 results | Live |
| Redis, Dragonfly (search indexes and Redis 8 vector sets) | index's | No | Yes (a `VECTOR_RANGE` query; a vector set's `EPSILON`) | RRF, weighted (`FT.HYBRID`); no keywords field | No | No | `FT.SEARCH` KNN over the index; `VSIM` for a vector set | `FT.HYBRID` is Redis 8.4+ and Dragonfly 1.39+; a vector set's `EPSILON` is written for Redis 8.0.0 to 8.0.3 and 8.2.0 to 8.2.1 as those versions read it | Redis 8.10.3 and Dragonfly 2.0.0 live |
| Valkey | index's | No | No | No | No | No | `FT.SEARCH` KNN (valkey-search); up to 10,000 results | | valkey-bundle 9.1.3 live |
| Cassandra, ScyllaDB, Astra DB | index's (the index's similarity function) | Yes (`WHERE` on SAI columns) | No | No | No | No | `ORDER BY column ANN OF [...]` over the vector index (SAI; `vector_index` on ScyllaDB); up to 1,000 results | Cassandra before 5.0 is refused with the version needed | Cassandra 5 live; ScyllaDB and Astra unit |
| MongoDB (Atlas Vector Search) | index's | Yes (only on fields the index declares as `filter`) | Yes | RRF (`$rankFusion`, 8.0+), weighted (`$scoreFusion`, 8.3+); keywords field: a text field of an Atlas Search index | No | No | `$vectorSearch` over the field's `vectorSearch` index; up to 10,000 results | Older servers are refused with the version needed | Atlas Local live |
| FerretDB, Cosmos DB for MongoDB vCore | index's | Yes (fields with an ordinary index) | Yes | No | No | No | `$search` with `cosmosSearch` | | FerretDB 2 live; vCore unit |
| Amazon DocumentDB | cosine, L2, inner product | No | Yes | No | No | No | `$search` with `vectorSearch`: an index of the metric serves it, otherwise it is exact | | Unit |
| Azure Cosmos DB (NoSQL) | cosine, L2, inner product | Yes | No | RRF, weighted (weighted rank fusion); keywords field: a text field with a full-text policy | No | No | `VectorDistance` with the container's vector index | | Emulator live (vector); hybrid unit |
| Couchbase | cosine, L2, squared L2, inner product | Yes | Yes | No | No | No | `APPROX_VECTOR_DISTANCE`, served by a GSI vector index (hyperscale or composite) of the same similarity | 8.0+ `APPROX_VECTOR_DISTANCE`; 7.6.6 to 8.0 the exact `VECTOR_DISTANCE`; older servers refused with the version needed | Enterprise 8.0 live |
| libSQL / Turso | cosine, L2 | Yes | Yes | No | No | No | `vector_top_k` through the named `libsql_vector_idx` when the metric is the index's (cosine when it doesn't say); otherwise exact | The index is not used with grid filters | `sqld` 0.24.33 live |
| DuckDB | cosine, L2, inner product | Yes | Yes | No | No | No | `vss`'s HNSW index of the same metric serves the `array_*` distance; otherwise exact | DuckDB 0.10 to 1.0 get the equivalent expressions (they lack `array_cosine_distance` and `array_negative_inner_product`) | 2.0.0 live |
| Arrow Flight SQL (GizmoSQL) | cosine, L2, inner product | Yes | Yes | No | No | No | As DuckDB, when the server has `vss` | The version names the engine behind: SQLite and Dremio are refused with the reason; another engine refuses DuckDB's functions with its own error | GizmoSQL with DuckDB 1.5.5 live (no `vss` there) |
| ClickHouse | cosine, L2, inner product, L1 | Yes | Yes | No | No | No | A `vector_similarity` index serves the search when the distance function is the index's; otherwise exact | Before 22.6 the distances are written with `arraySum(arrayMap(...))`; `dotProduct` over arrays is 23.5+ | Latest image and 22.8 live; the index forms 25.3 and 25.8 |
| Timeplus Proton | cosine, L2, L1 | Yes | Yes | No | No | No | None: Proton has no vector index; its own distance functions scan | | Live |
| BigQuery | cosine, L2 | Yes (in the base table's query) | Yes | No | No | No | `VECTOR_SEARCH` uses the column's vector index when there is one (trained with Euclidean, whatever the distance); otherwise exact | The emulator has no `VECTOR_SEARCH`: it gets the exact `COSINE_DISTANCE` / `EUCLIDEAN_DISTANCE` form | Emulator (exact form); `VECTOR_SEARCH` unit |
| Cloud Spanner | cosine, L2, inner product | Yes | Yes | No | No | No | `APPROX_*` functions through the named vector index when its metric is the one searched and the column's element is known; otherwise the exact distance functions | The index is not used with grid filters | Emulator live |
| Snowflake | cosine, L2, inner product, L1 | Yes | Yes | No | No | No | None: Snowflake has no vector index; the similarity functions scan | | Unit |
| Neo4j | cosine, L2 | Yes (the exact search only) | Yes | No | No | No | `db.index.vector.queryNodes` over the label's vector index when the request has no filters and asks for the index's similarity; otherwise an exact search with `vector.similarity.*` | Before 5.11 refused (no vector index); 5.11 to 5.18 have the index but not the exact functions | Live |
| Memgraph | index's | No | Yes | No | No | No | `vector_search.search` over the label's index | Before 3.0 refused | Live |
| HelixDB | index's (cosine, `l2`, `l1`) | Yes (they pick the candidates before the search) | Yes (on `$distance`, in HelixDB's scale) | No | No | No | The label's HNSW index (`vector_search_nodes` / `_edges`, `_within` with filters); up to 800 results | A tenant-partitioned index is refused by the server | v0.0.19 live |

### Notes

- **Metrics.** Where the cell says "index's" or "collection's", the metric is fixed by the column's index or the collection's definition, so the panel doesn't offer one. The score's direction comes from it: Qdrant, Pinecone and Ahnlich's `hnsw` read it from the index's metric the request carries (a distance on a Euclidean index); without it they say "higher is closer".
- **MongoDB Atlas** applies the grid's filters as the `$vectorSearch` pre-filter, which only takes fields the index declares as `filter` and comparison operators (no regular expressions, no nulls). Any other filter is refused with the reason; it is never applied after the search.
- **Cassandra** can't select `*` next to a function, so the query names the table's columns. Only columns with an SAI index can filter next to `ANN OF` (the server says which are not). ScyllaDB's vector search needs its separate Vector Store service, and its version isn't checked.
- **Azure Cosmos DB** hybrid search needs the container's full-text policy and a full-text index on the keywords field. A hybrid row's `score` is its vector distance and the rows follow the fused rank.
- **Weaviate** refuses filters on a text with "contains", "starts with" or "ends with" (the match depends on the property's tokenization, which the request's column types don't carry) and filters on a vector column. Each filter value is typed by its property.
- **Qdrant and Milvus** hybrid search needs a keywords field: a sparse vector the server fills with BM25 (Qdrant also takes a payload field with a scoring full-text index). A hybrid search's score is the fusion's, so a threshold is refused there.
- **SQL Server DiskANN.** `VECTOR_SEARCH` needs `PREVIEW_FEATURES` turned on in the database; without it the error says what to turn on. The index search is written when the request names a DiskANN index of the metric searched.
- **MariaDB, libSQL and Spanner** use the vector index only without grid filters: the index would filter only the few rows it found, so with filters the search is exact (MariaDB skips the index for the order; libSQL and Spanner use their exact distance functions). Neo4j's `queryNodes` has no filters, so with filters it runs the exact `vector.similarity.*` search. SQL Server 2025's `TOP_N` form filters after the search, so with filters it is exact too.
- **Elasticsearch** RRF (the `rrf` retriever and the search's `rank`) needs an Enterprise or trial license: a basic license answers 403. From 9.2 the request asks for the vectors in the hits (`exclude_vectors: false`, which older servers refuse), so a result can be searched from in turn.
- **Redis family.** Hybrid search runs the keywords' words (any of them, in every TEXT field) against the index. DBine doesn't send grid filters: the browse doesn't filter on the server either, and RediSearch's TAG, NUMERIC and TEXT matching isn't the grid's. A search index's vector blob is written in the field's type, read from what the open sessions know of the index (FLOAT32 when none read it).
- **Query vector element.** Oracle, SQL Server, Db2, Snowflake, HANA, Spanner, MongoDB and others write the query vector in the column's own element (float16, int8, binary…) when the column's type is known, because they compare only vectors of the same element. Where it is unknown the driver writes float32.
- **A text turned into a vector by an AI model** works for a dense vector column of any engine that has the search; "Text by the server" only says that the engine does it itself.

### Engines without a vector search

| Engine | What is missing | Reason |
|---|---|---|
| Amazon Neptune | Vector search | Neptune Database has no vector index or similarity function. |
| Amazon Keyspaces | Vector search | Keyspaces has no vectors. |
| Amazon Aurora MySQL | Vector search | Its MySQL 8 has no vector type. |
| Cloud SQL for MySQL | Vector search | **Explicit pending item.** Its embeddings (`VARBINARY` columns with its own functions and SCANN indexes) are cloud-only with no emulator to test against, and DBine doesn't read them as vectors. |
| MySQL HeatWave | Vector search | `DISTANCE()` and the vector store are HeatWave's only, so a MySQL server has nothing to run. |
| Amazon Redshift, Materialize, H2, Denodo, Yellowbrick, Amazon Aurora DSQL | Vector search | The engine has no vector type DBine drives (Aurora DSQL loads no extensions). |
| SQL Server 2022 and earlier, `sqlserver_legacy`, Fabric Warehouse, Babelfish (TDS) | Vector search | The `vector` type is SQL Server 2025's and Azure SQL's. SQL Server 2022 and earlier are refused with the release needed when a search is attempted; the other three have no vector type. |
| Db2 for i, Db2 for z/OS, Firebird, Informix, Teradata, Vertica, Netezza, Exasol, SAP ASE, SQL Anywhere, Spark and Hive over ODBC, Access, Altibase, CUBRID, generic ODBC | Vector search | None has a native vector column type; only Db2 LUW's preset searches. |
| SQLite | Vector search | A libSQL file's vector columns are decoded, edited and moved, but SQLite has no `vector32()` or vector distance functions and can't use libSQL's index. |
| CouchDB, DynamoDB, etcd | Vector search | The engine has no vectors; DynamoDB's vector search goes through OpenSearch zero-ETL or S3 Vectors, separate services. |
| Databricks, Azure Databricks | Vector search | Vector search indexes are a separate service (Mosaic AI Vector Search), not SQL. `vector_search()` runs as an ordinary query, always after the assistant's approval. |
| Trino, Starburst, Athena | Vector search | No vector type or index; array similarity functions run as ordinary queries. |
| Power BI | Vector search | DAX models have no vectors. |
| Valkey, Dragonfly | Vector sets | Only Redis 8 has vector sets (`VSIM`). |
| Redis, Valkey, Dragonfly, Open Distro, Memgraph, DocumentDB | Grid filters with the search | Redis, Valkey and Dragonfly: the browse doesn't filter on the server, and RediSearch's matching isn't the grid's. Open Distro's k-NN plugin has no filter. Memgraph's `vector_search.search` takes none. DocumentDB's `$search` with `vectorSearch` takes no filter. The panel says the search covers the whole table. |
| Valkey | Threshold | valkey-search has no range query and doesn't sort by the distance (its KNN comes sorted). |
| Chroma | Threshold, text, sparse vectors, keywords | `query` has no distance cutoff. Chroma's server embeds nothing (`query_texts` is the Python and JS clients' own, run before the request). Sparse and hybrid search were Chroma Cloud's `search` only, which is shutting down: not offered. |
| Pinecone | Threshold, keywords, text, document indexes | `query` has no threshold. Pinecone ranks keywords only as a sparse vector made by a model. An integrated index's `records/namespaces/<namespace>/search` names the namespace in its path, which the request doesn't carry. Document indexes (API 2026-07) are searched with `documents/search`. |
| LanceDB | Sparse vectors, text, keywords | LanceDB's embedding functions and hybrid search are the clients', and the SQL form has none. |
| Ahnlich | Threshold, sparse vectors, keywords; a text on the database; a vector on the AI proxy | `GETSIMN` takes the closest n only. Only the AI proxy embeds a text, and it searches with text (or images) only. |
| Weaviate | Sparse vectors | Weaviate has none. |
| Weaviate, Milvus, Qdrant, Manticore | Threshold on a hybrid search | The fused score is neither a similarity nor a distance. Weaviate has no smallest score. |
| Qdrant | A fusion by score; a dense vector from a text | DBSF normalizes each side and adds them unweighted, and Qdrant documents an alpha-weighted sum of raw scores (cosine and BM25 are on different scales) as unreliable. A dense vector from a text needs an inference model that an open-source server doesn't have; Qdrant Cloud's needs one the request doesn't name. |
| Qdrant | Weighted RRF from the panel | **Explicit pending item.** The driver writes weighted RRF (`[alpha, 1 - alpha]`, Qdrant 1.17+) when the request has an `alpha`, but the spec offers only `rrf` and the panel sends `alpha` only with the weighted fusion, so the panel can't ask for it. |
| Solr | Hybrid search; choosing a metric | Solr 9 has no fusion of rankings, and a keyword query needs fields (`df`, `qf`) the driver doesn't know. The field type fixes the similarity. |
| Cosmos DB (NoSQL) | Threshold | A subquery can't have `TOP` or `ORDER BY`, and the emulator answers a `VectorDistance` in the `WHERE` inconsistently. |
| Cassandra | Threshold; choosing a metric | CQL has no subquery and doesn't filter by a function. The index's similarity function scores. |
| MongoDB (FerretDB, vCore, DocumentDB) | Hybrid search | Those servers have no fusion stage. |
| Couchbase | Search (FTS) vector indexes; fields kept as base64 | The request doesn't say which kind of index the field has, and a base64 field's index key is `DECODE_VECTOR(field, false)`, which the query would have to repeat. |
| Db2 LUW | Vector index; searching INT8 columns with a `FLOAT32` query | Db2 12.1.2 has no vector index. DBine writes an `INT8` query for an `INT8` column when it knows the type; where it doesn't, Db2 refuses the mismatch (`SQL0461N`). |
| BigQuery | Inner product | The reference doesn't say which way the `DOT_PRODUCT` distance goes, so the score's direction can't be known. |
| Elasticsearch, OpenSearch | Hybrid search without a license or before the version | Elasticsearch's RRF needs an Enterprise or trial license (a basic one answers 403). OpenSearch's hybrid is 2.10+ (weighted) and 2.19+ (RRF). |

## Databases in local containers

DBine recognizes a database running in a local container by its image and its
port ([docker-detection.md](docker-detection.md) has the images and the
variables each one's login comes from). These engines aren't detected:

| Engines | Why |
|---|---|
| Athena, BigQuery, Databricks, Snowflake, Spanner, Aurora, AlloyDB, Cloud SQL, Aurora DSQL, Azure SQL, Fabric, Keyspaces, Neptune, Pinecone, Power BI, Redshift, DocumentDB, Oracle Autonomous Database | Cloud services: they don't run in a local container. The Spanner and Pinecone local emulators need a project, instance or index created inside them first, which their image doesn't say. |
| SQLite, DuckDB, LanceDB, FAISS, Access, dBase | Files, not servers. |
| kdb+, KX's images, SAP ASE (Sybase), SQL Anywhere, Teradata, Netezza, MaxDB, Db2 for i and z/OS, Ingres, Dameng, GBase 8s, Kingbase, EDB, Denodo, Yellowbrick, Ocient, SQream, NuoDB, Cloudera, Spark, Zen, NetSuite, Cache, VeloDB, TimechoDB, Timeplus, Fujitsu, Cloudberry, Greengage, H2, Arrow Flight SQL, Phoenix / Avatica, HelixDB | No public image with a stable name and port to recognize: they run from licensed or vendor-specific images, or from their own tools. An image of theirs on a port only one engine uses (5432, 3306…) is still recognized by that port, as the engine of that protocol. |

## Costly queries

The Monitor's [Costly queries](top-queries.md) view:

- **SQL Server family:** SQL Server (also the legacy-TLS driver), Azure SQL,
  Synapse, Fabric and Babelfish.
- **PostgreSQL family:** PostgreSQL, TimescaleDB, AlloyDB, Cloud SQL, Aurora
  PostgreSQL, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry, Greengage,
  KingbaseES, CockroachDB, Redshift, Yellowbrick, CrateDB, Materialize,
  openGauss and H2.
- **MySQL family:** MySQL, Aurora MySQL, Cloud SQL for MySQL, MariaDB, TiDB,
  OceanBase, SingleStore, Doris, VeloDB, StarRocks, Databend and GreptimeDB.
- **ODBC and SQL:** Oracle, Db2 LUW, SAP HANA, Sybase ASE, IRIS, Caché, NuoDB,
  MaxDB, Ignite 2, Informix, GBase 8s, Teradata, Vertica, Exasol, Netezza,
  Dameng, Ocient, MonetDB, Virtuoso, Impala, Hive and Cloudera.
- **Documents, key-value and graph:** MongoDB, Couchbase, OpenSearch, Neo4j,
  ScyllaDB, Redis, Valkey and Dragonfly.
- **Analytics, cloud and time series:** ClickHouse, Timeplus Proton, Snowflake,
  BigQuery, Databricks, Azure Databricks, Trino, Presto, Starburst, Spanner,
  Athena, Dremio, Drill, InfluxDB 3, TDengine, Phoenix, IoTDB and TimechoDB.

**Tried on a live server:** SQL Server 2022 (also with the legacy-TLS driver),
PostgreSQL, TimescaleDB, YugabyteDB, Greengage, Cloudberry, CockroachDB,
CrateDB, Materialize, openGauss, H2, Babelfish, MySQL, MariaDB, TiDB (8.5.3 and
7.5.1), OceanBase 4.4.2, Doris 4.1.3, GreptimeDB 1.2.1, Oracle, Db2 LUW 12.1.5,
MongoDB (`$queryStats` on 9.0.8, profiler on 7.0), Couchbase 8.0, OpenSearch
2.17, Neo4j 5.26, ScyllaDB, Redis, Valkey, Dragonfly, ClickHouse, Timeplus
Proton, Trino, Presto, Dremio, Drill, InfluxDB 3 and Phoenix.

**Tried only in part:**

- StarRocks: against a hand-made table with the AuditLoader plugin's documented
  columns.
- Databend: the SQL, against a copy of the table.
- TDengine: the read, over rows the test inserted.
- IoTDB: only the notice about the setting.

**Only against the vendor's documentation:** Azure SQL, Synapse (both pools),
Fabric, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, Greenplum,
KingbaseES, Redshift, Yellowbrick, Aurora MySQL, Cloud SQL for MySQL, VeloDB,
SingleStore, SAP HANA, Sybase ASE, IRIS, Caché, NuoDB, MaxDB, Ignite 2,
Informix, GBase 8s, Teradata, Vertica, Exasol, Netezza, Dameng, Ocient, MonetDB,
Virtuoso, Impala, Hive, Cloudera, Snowflake, BigQuery, Databricks, Azure
Databricks, Starburst, Spanner, Athena and TimechoDB.

Plan forcing: SQL Server and Azure SQL with Query Store, Oracle, TiDB 6.6+ and
OceanBase.

| Engine | What is missing | Reason |
|---|---|---|
| SQL Server, Azure SQL | Native periods, waits and plan forcing without Query Store or for the whole server | Query Store is per database. The plan cache (`sys.dm_exec_query_stats`) keeps totals per plan, without waits or a way to force one. |
| SQL Server 2016 | Waits | Query Store records waits per query since SQL Server 2017. |
| Synapse dedicated pool | CPU, reads, rows and plan forcing | Its Query Store stores zeros for them and can't force a plan. |
| Synapse serverless pool, Fabric | Waits, plans and plan forcing | `sys.dm_exec_requests_history` and `queryinsights.exec_requests_history` keep runs, with neither waits nor plans. |
| Babelfish | Native periods, waits, plans, plan forcing and the database of each statement | `pg_stat_statements` keeps totals for all T-SQL databases together, without plans. Estimating a plan is pending. |
| Oracle | Native periods | `V$SQLSTATS` keeps totals. The history is in AWR, which needs a paid pack. |
| PostgreSQL family with `pg_stat_statements` or `sys_stat_statements` | Native periods, CPU time, kept plans, compiled values and plan forcing | The view keeps totals since its last reset, no CPU time and no plans; PostgreSQL has no call that pins a plan. |
| PostgreSQL family with `pg_stat_statements` | Waits other than disk | It only times block reads and writes, with `track_io_timing` on. |
| PostgreSQL before 16 and engines based on it | Plan of a statement with parameters | The text is kept without its values, and `EXPLAIN (GENERIC_PLAN)` appears in PostgreSQL 16. |
| Greenplum, Cloudberry, Greengage | Queries planned by GPORCA | `pg_stat_statements` doesn't count them; it has the other optimizer's and definition statements. |
| CockroachDB, Redshift, Yellowbrick | Plan forcing | The plans are read from their histories. A force script is pending. |
| CrateDB | Waits, kept plans, plan forcing | `sys.jobs_log` keeps times per run; the plan is estimated now. |
| Materialize | Waits, plans, plan forcing, every run | The activity log is a sample, redacted (no values to estimate a plan from). |
| openGauss | Native periods, plans, plan forcing, the database of each statement | `dbe_perf.statement` keeps totals without values, plans or database. |
| H2 | Native periods, waits, kept plans, plan forcing | `INFORMATION_SCHEMA.QUERY_STATISTICS` keeps totals; the plan is estimated now. |
| MySQL, MariaDB | Native periods, waits other than locks, compiled values and plan forcing | The statement summary keeps totals, with lock time as its only wait, and no plans; there is no call that pins a plan. |
| MariaDB | 95th percentile and plans | Its statement summary has neither `QUANTILE_95` nor `QUERY_SAMPLE_TEXT`, so there is no statement with its values to estimate from. |
| TiDB before 6.6 | Plan forcing | `CREATE GLOBAL BINDING FROM HISTORY` appears in 6.6. |
| OceanBase, SingleStore | Native periods | The plan cache keeps totals since each plan got in. |
| SingleStore | Plan forcing | A force script is pending. |
| Doris, VeloDB | Waits, kept plans, plan forcing | The audit log has a row per run without them; the plan is estimated now. |
| StarRocks | Waits other than queue, kept plans, plan forcing | Same, and the log needs the AuditLoader plugin. |
| Databend | Waits other than queue, kept plans, plan forcing; self-hosted without a license | `system_history` needs `[log.history]` and an Enterprise license outside Databend Cloud. |
| GreptimeDB | Runs under the threshold, waits, kept plans, plan forcing | `greptime_private.slow_queries` only has runs over `slow_query.threshold`. |
| Db2 LUW | Native periods, plan forcing | `MON_GET_PKG_CACHE_STMT` keeps totals. A force script is pending. |
| SAP HANA | Native periods, waits other than locks, plan forcing | `M_SQL_PLAN_CACHE` keeps totals per cached plan. A force script is pending. |
| Sybase ASE | Native periods, plans, plan forcing | `monCachedStatement` keeps totals and waits; DBine reads no plan from it. |
| IRIS, Caché | Native periods, waits, plan forcing | `INFORMATION_SCHEMA.STATEMENTS` keeps totals and the plan's text. |
| NuoDB, MaxDB, Ignite 2 | Native periods, waits, plans, plan forcing | `QUERYPERFORMANCEMETRICS` (current hour only), `COMMANDSTATISTICS` and `SQL_QUERIES_HISTORY` keep totals only. |
| Informix, GBase 8s | Plans, plan forcing | `syssqltrace` has runs and waits; DBine reads no plan from it. |
| Teradata, Vertica, Exasol, Netezza, Dameng, Ocient, MonetDB, Virtuoso, Impala, Hive, Cloudera | Waits, plans, plan forcing | DBine reads their query logs, which give runs and times. Plans from these engines in this view are pending. |
| MongoDB with `$queryStats` | Native periods, plans | It keeps totals per query shape since the server started. |
| MongoDB with the profiler, Couchbase, Neo4j | Waits, plan forcing | Their records have times and plans, not waits. A force script is pending. |
| Couchbase | Requests faster than the threshold | `system:completed_requests` only keeps those over `queryCompletedThreshold`. |
| OpenSearch | Anything but the slowest searches, waits, plans | Query Insights keeps only top searches per window. |
| ScyllaDB | Waits, plans, runs under the threshold | `node_slow_log` has one row per slow request. |
| Redis, Valkey, Dragonfly | Statements (commands only), native periods, waits, plans | `INFO commandstats` counts calls and time per command. `SLOWLOG` lists single slow calls, so it stays in the Monitor. |
| ClickHouse, Timeplus Proton | Kept plans, other nodes' queries, plan forcing | `system.query_log` is local to each node and keeps no plan. |
| Snowflake, BigQuery, Athena, Trino, Presto, Starburst, Spanner, Dremio, Drill, Phoenix | Plan forcing | These engines' histories offer no call to pin a plan. |
| BigQuery, Spanner, Dremio, Drill, Phoenix | Waits | The history DBine reads reports none. |
| Trino, Presto, Starburst | Older history | The coordinator lists only its last `query.max-history` queries; more takes an event listener. |
| Spanner | Queries outside the top CPU ones of each interval | `QUERY_STATS_TOP_*` keeps only those. |
| Databricks, Azure Databricks | Plans, plan forcing, the catalog of each query | The query history has no plan and doesn't say the catalog. |
| InfluxDB 3 | Plans, plan forcing, the database of each query | `system.queries` has neither. |
| TDengine, IoTDB, TimechoDB | Waits, plans, plan forcing | The slow query log and `current_queries` keep runs and times only. |
| IoTDB, TimechoDB before 2.0.8 | The whole view | `current_queries` appears in 2.0.8. |

Engines without the view:

| Engine | What is missing | Reason |
|---|---|---|
| Denodo | The view | Its history is in Denodo Monitor, which VQL can't read. |
| RisingWave | The view | It keeps no history of finished statements. |
| Aurora DSQL | The view | Statement statistics are only in CloudWatch, not reachable by SQL. |
| Manticore | The view | Finished queries go only to a log file on the server. |
| Elasticsearch, Open Distro | The view | Slow logs are only in server files. |
| FerretDB | The view | It has no profiler and no `$queryStats`. |
| Amazon DocumentDB | The view | Its profiler writes to CloudWatch Logs. |
| Memgraph | The view | It keeps no query history. |
| Neptune | The view | The slow query log is in CloudWatch. |
| Cassandra | The view | Its slow, audit and full query logs go to files. |
| Amazon Keyspaces | The view | It only sends per-table metrics to CloudWatch. |
| CouchDB, HelixDB, etcd | The view | They keep no statement history. |
| OrientDB | The view | The community edition has no per-command statistics. |
| Solr | The view | It has metrics per handler; slow queries go to a log file. |
| DynamoDB | The view | CloudWatch reports consumption by table and key, not by statement. |
| Cosmos DB | The view | Query statistics go to Azure Monitor. |
| Firebird | The view | `MON$` tables show only what is running, and trace keeps no table. |
| Qdrant | The view | It keeps only the slowest run of each group, without totals. |
| Milvus | The view | It keeps only the last few slow queries in memory. |
| Weaviate | The view | Slow queries are in the server log. |
| Chroma, Pinecone, LanceDB, FAISS, Ahnlich | The view | They keep no query history. |
| Db2 for i | The view | Its plan cache is only readable by dumping it into a table (`QSYS2.DUMP_PLAN_CACHE`), and DBine writes nothing for this. |
| Db2 for z/OS | The view | `EXPLAIN STMTCACHE` writes into user tables and needs the IFCID 318 trace. |
| SQL Anywhere | The view | These statistics are only for its profiler. |
| Spark, Kyuubi | The view | Queries are only in Spark's web UI, not in SQL views. |
| Altibase | The view | Its plan cache counts uses, not times. |
| CUBRID | The view | Slow queries are in the broker's files. |
| Access, dBase | The view | They are files without a server that could keep statistics. |
| NetSuite | The view | SuiteAnalytics Connect is a read-only service without query statistics. |
| Ingres, Mimer, OpenEdge, Zen, SQream, HeavyDB, Machbase, Ignite 3 | The view | No statistics of finished statements are available through SQL. |
| Generic ODBC preset | The view | It doesn't know the engine's statistics: use the engine's preset. |
| DuckDB | The view | There is no server history; its log is per process and off. |
| SQLite | The view | It is embedded, with no server history. |
| libSQL | The view | Statistics are only in the platform's API. |
| Flight SQL | The view | The protocol has no call for history. |
| kdb+ | The view | It has no built-in query log. |
| ksqlDB | The view | It only lists persistent queries. |
| Power BI | The view | Its views show only each session's last command. |
| InfluxDB 1.x, 2.x | The view | 1.x shows only running queries; 2.x writes its log to the server's own log. |
