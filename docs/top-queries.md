# Costly queries

A connection's Monitor has a **Costly queries** view next to the dashboard and
[Processes](processes.md): the statements that cost the server the most, from
the statistics the engine already keeps. It answers which ones cost the most
in a period, what they waited for and which plan they used, and which ones got
worse.

Every read is read-only. DBine installs nothing and never turns on a feature,
an extension or a setting. When something is missing (a source or a
permission), a notice says what it is.

## What it shows

- **Period**: last hour, last 24 hours (the default), last 7 days, last 30
  days or everything the server keeps.
- **Database**: one database (in Oracle, a schema) or the whole server. Some
  engines don't say which database a statement used: they show the whole
  server.
- **Order by**: total time, mean time, CPU, reads or runs. The list holds up
  to 100 statements. An engine that reports no CPU time orders by total time.
- **Columns**: share of the listed time, runs, total, mean, 95th percentile,
  maximum, CPU, reads, disk reads, rows examined, rows, last run and database.
  A column the engine doesn't report isn't shown; it is never a zero.
- **Text search** over the statements and their ids.
- **Show the catalog's**: statements that only read the server's catalog are
  left out, and the checkbox says how many. They are the ones DBine sends to
  fill its explorer and its Monitor, and those of other administration tools:
  most engines don't record who sent a statement. One that also reads a table
  of yours is always listed. SQL engines only.

Selecting a statement opens its detail:

- Its full text, to copy or open in the query editor, and in the optimizer
  when the text has no parameter markers.
  Values are replaced by the engine's markers or by `?`, and so are the
  passwords of statements such as `CREATE ROLE`. SQL Server's own
  sources and Oracle keep the text as it was sent, so there a statement
  written with values instead of parameters shows them.
- Its waits, by category: CPU, disk, locks, memory, parallelism, network,
  transaction log and other. The tooltip has the engine's own name.
- The plans it ran with: runs, mean time, reads per run and whether it is
  forced. Each one opens in DBine's plan view, with the values it was
  compiled for when the engine keeps them.

The view reads when it opens, when a filter changes and when you refresh. On
engines that only keep totals (**Snapshots** in [By engine](#by-engine)) it
also reads every 5 minutes while it is visible. Engines with periods of their
own aren't polled, because some bill each read. An engine without a Monitor
dashboard opens on this view.

## Periods and snapshots

Some sources keep figures by period (**Native** in [By engine](#by-engine)).
The others only keep totals, so DBine saves a snapshot of the counters on each
read, and a period is the difference between two snapshots.

- The first time there is nothing to compare with: the view shows the totals
  since the server started counting, and says so.
- A period starts at the last snapshot taken before it, or at the oldest one
  there is. The view shows the date it really starts.
- A snapshot holds ids and figures of up to 500 statements, with the name of
  each one's database (and its collection in MongoDB). It never holds their
  text.
- DBine keeps every snapshot of the last two hours, one an hour up to a day,
  and one a day up to 30 days.
- Snapshots are encrypted on your machine. Without a keychain to keep the key
  in, they stay in memory and are lost when DBine closes. Deleting the
  connection deletes them.
- If the server's counters were reset (a restart, for example), the earlier
  snapshots aren't used.
- In a period worked out from snapshots, a statement that was already there
  has no maximum or 95th percentile: those figures belong to all its runs.
- Nothing is recorded while the view is closed.

## Got worse

A statement is compared with the same length of time just before, or with
what the oldest snapshot allows. It is marked **Got worse** when all of this
holds:

- at least 5 runs in each of the two periods;
- mean time, or reads (or rows examined) per run, at least twice what it was;
- at least 1% of the total time of the statements listed.

The mark adds **changed plan** when the most used plan is a different one.
Both things happened in the period; one isn't necessarily the cause of the
other. There is no comparison with **everything the server keeps**.

## Plans

| Engine | Plan | Compiled values |
|---|---|---|
| SQL Server, Azure SQL | Kept by Query Store or by the plan cache. | Yes, when the plan has them. |
| Synapse dedicated pool | Kept by Query Store. | Yes, when the plan has them. |
| Oracle | Kept in `V$SQL_PLAN`. | Peeked binds. |
| CockroachDB, Yellowbrick | The ones it ran with. | No |
| Redshift | The last run's. | No |
| PostgreSQL and the engines that use `pg_stat_statements` | Estimated now. A statement with `$1`-style parameters needs PostgreSQL 16 or later (`EXPLAIN (GENERIC_PLAN)`). | No |
| CrateDB, H2 | Estimated now. | No |
| MySQL 8 | Estimated now, from the sample the server keeps. | No |
| TiDB | Kept, with the actual rows. | No |
| OceanBase | Kept. | Yes |
| SingleStore | Kept in the plan cache. | No |
| Doris, VeloDB, StarRocks, Databend, GreptimeDB | Estimated now. | No |
| Db2 LUW | The cached section's. | No |
| IRIS, Caché | The statement's stored plan, as text. | No |
| SAP HANA | The cached one. | No |
| MongoDB (profiler), Couchbase | The last run's. | No |
| Neo4j | The one it used. | No |
| ClickHouse, Timeplus Proton, Spanner | Estimated now. | No |
| Snowflake | Kept by Snowflake for 14 days. | No |
| BigQuery | The stages of the last job. | No |
| Athena | The last run's. | No |
| Trino, Presto, Starburst, Dremio, Drill | Kept with the query. | No |
| Phoenix | Kept when `phoenix.log.level` is `DEBUG` or higher. | No |

The other engines show no plan. Stored plans can show literals in their
filters.

A plan "estimated now" is the one the server would choose today, not
necessarily the one the statement ran with, and the view says so.

Estimating another user's statement plans it on the server with your login,
and it only happens when you ask. Someone else wrote that text, so DBine
checks it first:

- It has to be a single query or data-change statement. The server confirms
  it where it can (PostgreSQL, MySQL). In the other engines, a statement with
  a semicolon inside gets no plan.
- PostgreSQL and MySQL run some functions while they plan. A statement that
  would call another user's function gets no plan, and the message names the
  function. That covers the functions the statement calls and those behind
  its views, and in PostgreSQL also those behind its types, operators,
  constraints and policies. Your own functions are fine, and so are a
  superuser's in PostgreSQL.
- PostgreSQL and MySQL do it in a read-only transaction that is rolled back.

Opening the statement in the editor and asking for its plan there has none of
these limits: you've seen what it does.

- **PostgreSQL** needs `pg_stat_statements` in the statement's database too.
- **MySQL**'s sample has the values of one real run. DBine uses it only to
  estimate the plan and never shows it as the statement's text. If the server
  cut the sample, there is no plan: `performance_schema_max_sql_text_length`
  sets the length.

## Forcing a plan

Where the engine can pin a plan, each plan has **Force…**, or **Release…** if
it is already forced. Both open a script in the query editor. DBine never runs
it.

- **SQL Server, Azure SQL** (with Query Store):
  `sys.sp_query_store_force_plan` or `sys.sp_query_store_unforce_plan`.
- **Oracle**: a SQL plan baseline, loaded as fixed with
  `DBMS_SPM.LOAD_PLANS_FROM_CURSOR_CACHE`. Releasing drops **all** the fixed
  baselines of that statement.
- **TiDB** 6.6 or later: a global binding
  (`CREATE GLOBAL BINDING FROM HISTORY USING PLAN DIGEST`).
- **OceanBase**: an outline (`CREATE OR REPLACE OUTLINE`, `DROP OUTLINE`). The
  statement has to belong to a database.

## By engine

**Native** means the engine keeps figures by period. **Snapshots** means it
keeps totals (see [Periods and snapshots](#periods-and-snapshots)).

### SQL Server family

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| SQL Server, Azure SQL | Query Store of the chosen database (2016+) | Native | Per statement, 2017+ | `VIEW DATABASE STATE` (`VIEW DATABASE PERFORMANCE STATE` on 2022) | `ALTER DATABASE [db] SET QUERY_STORE = ON` |
| SQL Server, Azure SQL | Plan cache (`sys.dm_exec_query_stats`): the whole server, or Query Store off | Snapshots | No | `VIEW SERVER STATE` | Always on |
| Synapse dedicated pool | Query Store, without CPU, reads or rows | Native | When Query Store has them | `VIEW DATABASE STATE` | `ALTER DATABASE [db] SET QUERY_STORE = ON` |
| Synapse serverless pool | `sys.dm_exec_requests_history` | Native | No | `VIEW SERVER STATE` | Always on |
| Fabric | `queryinsights.exec_requests_history`: 30 days, up to 15 minutes late | Native | No | Contributor role or higher in the workspace | Always on |
| Babelfish | `pg_stat_statements` | Snapshots | No | `pg_read_all_stats` to see other users' statements | `shared_preload_libraries` (needs a restart), then `EXEC sp_execute_postgresql 'CREATE EXTENSION pg_stat_statements WITH SCHEMA sys'` |

The legacy-TLS driver for old SQL Server versions works as SQL Server.

### Oracle

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| Oracle | `V$SQLSTATS` | Snapshots | Disk, locks, memory (concurrency), network (cluster) | `SELECT_CATALOG_ROLE` | Always on |

### PostgreSQL family

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| PostgreSQL, TimescaleDB, AlloyDB, Cloud SQL, Aurora PostgreSQL, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry, Greengage | `pg_stat_statements` | Snapshots | Disk only, with `track_io_timing = on` | `pg_read_all_stats` to see other users' statements | `shared_preload_libraries = 'pg_stat_statements'` (needs a restart) and `CREATE EXTENSION pg_stat_statements` |
| KingbaseES | `sys_stat_statements` | Snapshots | Disk only | To see other users' statements, a role that allows it | Load the extension |
| CockroachDB | `crdb_internal.statement_statistics`, by hour | Native | Locks, admission (sampled) | `VIEWACTIVITY` or `VIEWACTIVITYREDACTED` | `SET CLUSTER SETTING sql.metrics.statement_details.enabled = true` |
| Redshift | `SYS_QUERY_HISTORY`, 7 days | Native | Locks, queue | Without superuser, you may see only your own | Always on |
| Yellowbrick | `sys.log_query`, 7 days | Native | Locks, CPU, I/O | Without superuser, you may see only your own | Always on |
| CrateDB | `sys.jobs_log`, the latest runs, with 95th percentile | Native | No | Superuser or `AL` (otherwise only your own) | `SET GLOBAL PERSISTENT stats.enabled = true` |
| Materialize | `mz_internal.mz_recent_activity_log_redacted`: a sample, 24 hours | Native | No | `mz_monitor` or `mz_monitor_redacted` | `statement_logging_max_sample_rate` and `statement_logging_default_sample_rate` |
| openGauss | `dbe_perf.statement` | Snapshots | Disk | `monadmin` or `sysadmin` | — |
| H2 | `INFORMATION_SCHEMA.QUERY_STATISTICS` | Snapshots | No | Administrator | `SET QUERY_STATISTICS TRUE` (off by default) |

### MySQL family

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| MySQL, Aurora MySQL, Cloud SQL for MySQL | `events_statements_summary_by_digest` | Snapshots | Lock time | `SELECT` on `performance_schema` | `performance_schema = ON` and a restart |
| MariaDB | `events_statements_summary_by_digest` | Snapshots | Lock time | `SELECT` on `performance_schema` | `performance_schema = ON` (off by default) and a restart |
| TiDB | Statement summary history, all instances | Native | Yes | `PROCESS` to see everyone's | `SET GLOBAL tidb_enable_stmt_summary = ON` |
| OceanBase 4 | Plan cache statistics | Snapshots | Yes | `SELECT` on the `oceanbase` database | — |
| SingleStore | Plan cache of the aggregator | Snapshots | Yes | `PROCESS` and `SHOW METADATA` | — |
| Doris, VeloDB | `__internal_schema.audit_log` (Doris 2.1+) | Native | No | `SELECT` on the table | `SET GLOBAL enable_audit_plugin = true` |
| StarRocks | `starrocks_audit_db__.starrocks_audit_tbl__` | Native | Queue | `SELECT` on the table | Install the AuditLoader plugin |
| Databend | `system_history.query_history` | Native | Queue | `SELECT` on `system_history` | On in Databend Cloud. Self-hosted: `[log.history]` and an Enterprise license |
| GreptimeDB | `greptime_private.slow_queries` | Native | No | Read on the table | Only runs over `slow_query.threshold` (30 s by default) |

### Db2, SAP HANA and other ODBC engines

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| Db2 LUW | `MON_GET_PKG_CACHE_STMT` | Snapshots | Locks, disk, log | `EXECUTE` on it, or `SQLADM`, `DBADM` or `DATAACCESS` | — |
| SAP HANA | `M_SQL_PLAN_CACHE` | Snapshots | Locks | `CATALOG READ` (otherwise only your own) | — |
| Sybase ASE | `master..monCachedStatement` | Snapshots | Yes | `mon_role` | `enable monitoring`, `statement cache size`, `enable stmt cache monitoring` (`sp_configure`) |
| IRIS, Caché | `INFORMATION_SCHEMA.STATEMENTS` | Snapshots | No | Read on the view | — |
| NuoDB (4+) | `SYSTEM.QUERYPERFORMANCEMETRICS`, current hour | Snapshots | No | Read on the table | — |
| MaxDB (7.8+) | `SYSINFO.COMMANDSTATISTICS` | Snapshots | No | Database administrator | `SharedSQL = YES` |
| Ignite 2 | `SYS.SQL_QUERIES_HISTORY` | Snapshots | No | — | A version with `DURATION_TOTAL` |
| Informix, GBase 8s | `sysmaster:syssqltrace` | Native | Yes | Read on `sysmaster` | `SQLTRACE` in `onconfig`, or the `sysadmin` `task` function |
| Teradata | `DBC.QryLogV` (DBQL) | Native | No | `SELECT` on `DBC.QryLogV` and `DBC.QryLogSqlV` | DBQL logging for the users; written every 10 minutes by default |
| Vertica | `v_monitor.query_requests` | Native | No | `dbadmin` or `sysmonitor` to see everyone's | Always on |
| Exasol | `EXA_DBA_AUDIT_SQL` | Native | No | `SELECT ANY DICTIONARY` | Turn on Auditing in the database configuration |
| Netezza | `_V_QRYHIST`, the latest queries | Native | No | Read on the view | — |
| Dameng | `V$SQL_HISTORY` | Native | No | Read on the view | `ENABLE_MONITOR = 1`; keeps `SQL_HISTORY_CNT` statements |
| Ocient | `sys.completed_queries` | Native | No | Read on the view | — |
| MonetDB | `sys.querylog_calls` | Native | No | — | `CALL sys.querylog_enable()` |
| Virtuoso | `DB.DBA.SYS_QUERY_LOG` | Native | No | `dba` | `QueryLog` in `virtuoso.ini` |
| Impala | `sys.impala_query_log` | Native | No | Read on the table | Start with `--enable_workload_mgmt=true` |
| Hive (4.1+), Cloudera | `sys.query_history` | Native | No | Read on the table | `hive.query.history.enabled = true` |

### Documents, key-value and graph

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| MongoDB | `$queryStats` (Atlas M10 and up) | Snapshots | No | `queryStatsRead` | Provided by the server |
| MongoDB | `system.profile` of each database | Native | No | `dbAdmin` | `db.setProfilingLevel(1)` in each database |
| Couchbase | `system:completed_requests` | Native | No | Query System Catalog | Keeps requests over `queryCompletedThreshold` (1000 ms by default) |
| OpenSearch | Query Insights: the slowest searches | Native (older versions: current and last window) | No | `cluster:admin/opensearch/insights/top_queries` | `query-insights` plugin and `search.insights.top_queries.latency.enabled = true` |
| Neo4j | Query collector (`db.stats.retrieve('QUERIES')`) | Native | No | — | On by default; `CALL db.stats.collect('QUERIES')` |
| ScyllaDB | `system_traces.node_slow_log`, kept a day by default | Native | No | `SELECT` on `system_traces` | On every node: REST `storage_service/slow_query?enable=true&threshold=<µs>` |
| Redis, Valkey, Dragonfly | `INFO commandstats`: by command, without arguments | Snapshots | No | Run `INFO` | Always on |

### Analytics, cloud and time series

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| ClickHouse, Timeplus Proton | `system.query_log` | Native | Yes | `SELECT` on the table | On by default (`query_log`) |
| Snowflake | `ACCOUNT_USAGE.QUERY_HISTORY` (up to 45 minutes late); `INFORMATION_SCHEMA` for short periods or as fallback | Native | Yes | `SNOWFLAKE.GOVERNANCE_VIEWER` or `IMPORTED PRIVILEGES` | Always on |
| BigQuery | `INFORMATION_SCHEMA.JOBS`, or `JOBS_BY_USER` | Native | No | `bigquery.jobs.listAll` for everyone's, `bigquery.jobs.list` for yours | Always on |
| Databricks, Azure Databricks | `system.query.history`; the Query History API for short periods or as fallback | Native | System table only | `USE CATALOG` on `system`, `USE SCHEMA` and `SELECT` on `system.query` | Always on |
| Trino, Presto, Starburst | The coordinator's recent queries (100 by default) | Native | Queue | — | Always on (`query.max-history`) |
| Spanner | `SPANNER_SYS.QUERY_STATS_TOP_*`: the queries that used the most CPU | Native | No | `spanner.databases.select` or `spanner_sys_reader` | Always on; not in the emulator |
| Athena | Workgroup history: 45 days | Native | Queue | `athena:ListQueryExecutions`, `athena:BatchGetQueryExecution` | Always on |
| Dremio | `sys.jobs_recent` or `sys.jobs` | Native | No | Administrator to see everyone's | Always on |
| Drill | Stored query profiles | Native | No | — | Profile store |
| InfluxDB 3 | `system.queries` (1,000 by default) | Native | Permit time | Admin token, or access to system tables | Always on (`--query-log-size`) |
| TDengine 3 | `log.taos_slow_sql_detail`: runs over 10 s by default | Native | No | Read on the `log` database | taosKeeper with `monitor` on |
| Phoenix | `SYSTEM.LOG` | Native | No | Read on the table | `phoenix.log.level` in the client that runs the queries (off by default) |
| IoTDB, TimechoDB (2.0.8+) | `information_schema.current_queries` | Native | No | `SYSTEM` to see everyone's | `query_cost_stat_window` above 0 (minutes) |

## Notes by engine

- **SQL Server**: the plan cache only has what the server still holds, so
  evicted plans are missing.
- **Oracle**: only what is still in the shared pool. DBine never reads AWR or
  ASH, which need a paid pack.
- **Greenplum, Cloudberry, Greengage**: with GPORCA on (the default),
  `pg_stat_statements` doesn't count the queries it plans.
- **MySQL, MariaDB**: the reads are rows examined. When the statement summary
  is full, a notice says so (`performance_schema_digests_size`). CPU time is
  shown only when the server measures it.
- **ClickHouse, Timeplus Proton**: each node keeps its own log, so you see the
  node you are connected to.
- **BigQuery** bills each read, and in **Snowflake** each read runs on your
  warehouse.
- **Athena** reads at most the last 1,000 runs, and **Drill** the last 1,000
  profiles.
- **Phoenix** samples when there are more than 20,000 queries.
- **Redis, Valkey, Dragonfly**: this view replaces the Monitor's "most used
  commands" table.

What is missing in each engine, and why, is in
[`engine-support.md`](engine-support.md#costly-queries).

## Contract

A driver declares `Capabilities.top_statements`
(`TopStatementsSupport { window, waits, plans, force_plan }`) and implements
three read-only `Session` methods:

- `top_statements(&TopStatementsOptions) -> TopStatements`: `from` and `to`
  (only with `window`), `database`, `order_by` and `limit` (100 by default,
  500 at most). `TopStatements.support` says what this read has, which can be
  less than the capability (SQL Server without Query Store). `notes` says what
  couldn't be read.
- `statement_plan(&StatementPlanRef) -> StatementPlan`: the plan, its
  `compiled_params` and `estimated_now`.
- `plan_force_script(&StatementPlanRef, force) -> String`: the script, never
  run by the driver.

The types are in `crates/dbine-driver/src/top_statements.rs`; the snapshots
and "got worse" are in `crates/dbine-core/src/top_statements.rs`. The app's
commands are in [`api-commands.md`](api-commands.md#costly-queries).
