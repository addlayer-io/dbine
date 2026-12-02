# Health check

Reviews a database and lists what deserves attention, ordered by severity:
what is already a problem, what may become one and what is fine. Each finding
says what it means, which objects it involves and, when there is one, brings
a **fix** to open in a query.

## Where it is

Right-click a **database** › **Health check**. It opens in its own tab
(**Health**) and runs by itself; **Check again** repeats it.

## What it shows

- Findings grouped by severity: **Critical**, **Warnings**, **Information**
  and **OK**. What is fine is shown by choosing **Show what's OK**, so you can
  see it was checked.
- Each finding has its category (for example, Configuration, Performance,
  Space, Activity, Backups, Design), a one-line title, the detail of what it
  means and what to do, and the **objects** involved (up to a few hundred;
  the rest, "and N more").
- **Open in a query** opens the fix script. **DBine never runs it**: you
  review it and run it yourself.
- **Could not be checked** lists the checks that didn't run and why (missing
  permissions, an engine version that doesn't have it…). A failing check is
  skipped and doesn't stop the others.
- When it was checked (**Checked on…**).

The check runs on its own **read-only session** and can be cancelled.

## Common checks

Those DBine can answer on any engine with what it already reads:

| Check | Looks at | Severity |
|---|---|---|
| `connections` | Connection usage against the maximum (where the Monitor reports both). | Warning from 75 %; critical from 90 %. |
| `cache_hit` | The cache hit percentage. | Information under 90 %; warning under 80 %. |
| `long_queries` | Active queries over **5 minutes** (doesn't count DBine's own or system ones). | Warning. |
| `blocking` | Sessions blocked by others. | Warning up to 4; critical from 5. |
| `idle_in_transaction` | Sessions with an open transaction idle for more than **10 minutes**. | Warning. |
| `last_backup` | The last backup the engine records. | Warning with no recorded backups or older than **7 days**. |

They depend on the engine having a Monitor, processes and its own backups
respectively (see [`locks.md`](locks.md), [`processes.md`](processes.md) and
[`backups.md`](backups.md)). The backups one uses the engine's history:
backups made with other tools outside the server don't appear. Ahnlich has
no backups of its own, so the check isn't offered. In Qdrant it
counts only full-storage snapshots: a collection's snapshots belong to that
collection, not to the connection's database (`default`). In Milvus 3.0 it reads the
snapshots of the database's collections; Milvus 2.x keeps none (see
[`backups.md`](backups.md)).

## Each engine's own checks

Each driver adds its own. All are read queries on the catalog.

| Engine | What it checks |
|---|---|
| SQL Server, Azure SQL | Configuration (`AUTO_SHRINK`, `AUTO_CLOSE`, `PAGE_VERIFY`, `FULL` recovery without log backups, compatibility level, VLFs), statistics, unused indexes (with the window in which they were observed), untrusted constraints, foreign keys without an index, heaps and disabled indexes. |
| PostgreSQL and its family | Autovacuum off (global or per table), dead tuples, never-analyzed tables, the transaction ID limit (*wraparound*), unused indexes (`idx_scan = 0`, with the counters' window), invalid and duplicate indexes, foreign keys without an index, tables without a primary key and sequences near their limit. In CockroachDB, automatic statistics collection off; in Redshift, stale statistics and unsorted rows. |
| MySQL, MariaDB, TiDB, OceanBase | Tables without a primary key, MyISAM tables on an InnoDB server, unused and redundant indexes, fragmented tables, foreign keys without an index and tables with a collation different from the database's. |
| Oracle | Invalid objects, unusable indexes, nearly full tablespaces, stale or missing statistics, foreign keys without an index, tables without a primary key, sequences near their limit and the recycle bin. |
| SAP HANA | Invalid objects, columnar tables whose *delta* part needs merging (or with automatic merge off), tables without a primary key and virtual tables without statistics. |
| Firebird | The distance between the oldest interesting transaction and the next one, forced writes, index statistics never computed, inactive indexes and tables without a primary key. |
| ClickHouse | Partitions with too many active parts, detached or broken parts, lagging or read-only replicas, mutations that fail or don't finish and large tables with dates but no TTL (information only). |
| Snowflake | Time Travel retention at 0, large tables without a clustering key, small tables paying for automatic reclustering, long retention on large tables, dropped tables that Time Travel still holds and *warehouses* that don't suspend. |
| BigQuery | Large tables neither partitioned nor clustered, partitioned tables that don't require a partition filter, time-partitioned tables without expiration, the storage billing model that would cost less and a long *time travel* window. |
| Databricks | The *warehouse*'s auto-stop, predictive optimization off, Delta tables that retain deleted files for a long time and tables that aren't Delta. |
| Db2 LUW (ODBC) | Invalid objects, tables pending reorganization or in pending integrity, tables without RUNSTATS and without a primary key. |
| Sybase ASE (ODBC) | `sp_dboption` options that matter for recovery or access, the log sharing a device with the data and tables with no index at all. |
| Informix, GBase 8s (ODBC) | Database without transaction logging, tables without `UPDATE STATISTICS` and without a primary key. |
| Milvus | Collections that aren't loaded (they can't be queried) or are still loading; vectors without an index (the collection can't load); indexes whose build failed and indexes with many rows still waiting for their build; databases with a forced denial of writes or reads, and their quotas; memory or disk at 90% or more; authentication off; credentials sent over plain HTTP; `root` with its factory password; with the management port, components with an error and the metadata store or message queue reported unhealthy. Each has its fix where one exists (load, drop and make an index again, flush). The component checks need the management port. |
| Weaviate | Liveness and readiness of the server; each node's status and whether it accepts reads and writes; a Raft cluster that isn't synchronized; shards in read-only (`READONLY`, which Weaviate sets when the disk fills up or after an error), each with the request that puts it back to `READY`; vectors waiting for their index and the batch queue; shards with fewer replicas than their collection asks for and, in a cluster, collections kept on one node only; a connection without a key (the server allows anonymous access) and a key sent over plain HTTP. |
| Qdrant | What the server notes in `/issues` (fields without an index, too many collections); collections that are red, grey or yellow, optimizer errors and collection warnings; indexing off (`indexing_threshold` 0) and the optimizer off (`max_optimization_threads` 0); payload fields without an index on collections of 10,000 points or more, and indexes on a field no point has; more than 1 GiB of vectors in RAM without quantization, and in-RAM vectors against the machine's RAM; no API key, or a key sent over plain HTTP to a non-loopback host; exceeded quotas; in a cluster, dead replicas and `replication_factor` 1. Each has its fix where one exists, and the per-collection ones look at the first collections in alphabetical order and say how many were reviewed. |
| Pinecone | Indexes that failed to start, are disabled, or are still starting or scaling; deletion protection off; pod indexes nearly full (the fix is the next pod size) and dedicated read nodes nearly full or in error; serverless indexes with records and no backup or backup schedule (the fix is a weekly schedule); pod indexes; empty indexes; vector indexes that can be converted into document indexes (the fix runs the conversion); the API key sent over plain HTTP to a host that isn't this machine. Each has its fix where one exists |
| LanceDB | Small files a compaction would merge, too many fragments, deleted rows still on disk and rows an index doesn't cover yet, each with the `OPTIMIZE` that fixes it. It reads the tables' manifests, so it checks no server (the first 500 tables) |
| HelixDB | Whether the server is ready for queries (storage `fenced` or `failed` is critical, each with its meaning); elements whose index work the server holds back; and every check of `GET /v2/diagnostics` (storage durability, index publication, queries that miss an index…), each with its fix. On a Helix Cloud gateway, which serves neither `/healthz` nor `/v2/diagnostics`, there is one informational line |
| Faiss | Twelve checks over the index files: indexes DBine doesn't read or that are damaged, untrained ones, HNSW saved without their vectors (critical), indexes without ids of their own, ones that can't remove vectors, PQ and SQ that keep only an approximation, IVF with empty or lopsided lists, IVF searching one list (`nprobe` 1), fields files that aren't valid JSON, ids in the fields file that the index doesn't have, and `.pkl` files beside an index (never opened). Each has its fix where there is one. It reads the files, so it checks no server |
| Ahnlich, Ahnlich AI | The latency of `PING` (slow from 500 ms, critical from 2 s); the memory left to the allocator (warning under 20% free, critical under 10%: everything is in memory, and a write fails when none is left); a server that asks for no authentication; stores of 100,000 entries or more without an algorithm index (the fix makes an HNSW one); in a cluster, nodes the leader can't reach (the DB only). |
| Chroma | The server's own healthcheck (its executor and its log client ready); no API key, or a key sent over plain HTTP; per collection: emptied (its records deleted, its size kept), never written (no embedding yet, so no size), metadata keys whose inverted index is off (a `where` on them fails) and the document's full-text index off (a `where_document` fails). On Chroma Cloud: writes the indexes haven't taken in yet (`indexing_status`) and collections near the 256 forks a fork tree allows. Each has its fix where one exists. |

The other engines show only the common checks. The other ODBC profiles (Db2
for i and z/OS, Teradata, Vertica and the generic profile) have no checks of
their own because what is needed is in catalogs DBine doesn't read yet.

Some checks depend on the variant: for example, *vacuum* and *wraparound*
don't apply to CockroachDB or YugabyteDB, whose storage doesn't have them;
and the unused-index ones say **Inconclusive** if the counters cover less
than 14 days.

## Contract

One `Session` method with a default implementation:

- `health_checks(&mut self, database: &str) -> Result<Vec<HealthCheck>>`.
  By default it returns nothing and is added to the common checks. A
  `HealthCheck` carries `id`, `category`, `title`, `severity` (`ok`, `info`,
  `warning`, `critical`), `detail`, `objects` and `fix`.

The common checks come from `monitor()`, `processes()` and `backups()` in the
`database_health` command (in `src-tauri/src/commands/db_health.rs`), which
takes `connectionId`, `database` and a `runId` to cancel it with
`cancel_query` on `health:<runId>`. See [`api-commands.md`](api-commands.md).
