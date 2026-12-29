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
- **Database**: one database (in Oracle, a schema) or the whole server.
- **Order by**: total time, mean time, CPU, reads or runs. The list holds up
  to 100 statements. An engine that reports no CPU time orders by total time.
- **Columns**: share of the listed time, runs, total, mean, 95th percentile,
  maximum, CPU, reads, disk reads, rows examined, rows, last run and database.
  A column the engine doesn't report isn't shown; it is never a zero.
- **Text search** over the statements and their ids.

Selecting a statement opens its detail:

- Its full text, to copy or open in the query editor, and in the optimizer
  when the text has no parameter markers.
  Values are replaced by the engine's markers or by `?`. SQL Server's own
  sources and Oracle keep the text as it was sent, so there a statement
  written with values instead of parameters shows them.
- Its waits, by category: CPU, disk, locks, memory, parallelism, network,
  transaction log and other. The tooltip has the engine's own name.
- The plans it ran with: runs, mean time, reads per run and whether it is
  forced. Each one opens in DBine's plan view, with the values it was
  compiled for when the engine keeps them.

The view reads when it opens, when a filter changes and every 5 minutes while
it is visible.

## Periods and snapshots

SQL Server's Query Store keeps figures by period. The other sources only keep
totals, so DBine saves a snapshot of the counters on each read, and a period
is the difference between two snapshots.

- The first time there is nothing to compare with: the view shows the totals
  since the server started counting, and says so.
- A period starts at the last snapshot taken before it, or at the oldest one
  there is. The view shows the date it really starts.
- A snapshot holds ids and figures of up to 500 statements. It never holds
  their text.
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
| Oracle | Kept in `V$SQL_PLAN`. | Peeked binds. |
| PostgreSQL family | Estimated now. A statement with `$1`-style parameters needs PostgreSQL 16 or later (`EXPLAIN (GENERIC_PLAN)`). | No |
| MySQL 8 | Estimated now, from the sample the server keeps. | No |
| MariaDB | None | No |

A plan "estimated now" is the one the server would choose today, not
necessarily the one the statement ran with, and the view says so.

Estimating another user's statement plans it on the server with your login,
in a read-only transaction that is rolled back. It is the same as asking for
its plan in the editor, and it only happens when you ask. It takes a single
query or data-change statement.

- **PostgreSQL** needs `pg_stat_statements` in the statement's database too.
- **MySQL**'s sample has the values of one real run. DBine uses it only to
  estimate the plan and never shows it as the statement's text. If the server
  cut the sample, there is no plan: `performance_schema_max_sql_text_length`
  sets the length.

## Forcing a plan

In SQL Server (with Query Store) and Oracle, each plan has **Force…**, or
**Release…** if it is already forced. Both open a script in the query editor.
DBine never runs it.

- **SQL Server, Azure SQL**: `sys.sp_query_store_force_plan` or
  `sys.sp_query_store_unforce_plan`.
- **Oracle**: a SQL plan baseline, loaded as fixed with
  `DBMS_SPM.LOAD_PLANS_FROM_CURSOR_CACHE`. Releasing drops **all** the fixed
  baselines of that statement.

## By engine

| Engine | Source | Periods | Waits | Permission | How to turn the source on |
|---|---|---|---|---|---|
| SQL Server, Azure SQL | Query Store of the chosen database (2016+) | Native | Per statement, 2017+ | `VIEW DATABASE STATE` (`VIEW DATABASE PERFORMANCE STATE` on 2022) | `ALTER DATABASE [db] SET QUERY_STORE = ON` |
| SQL Server, Azure SQL | Plan cache (`sys.dm_exec_query_stats`): the whole server, or Query Store off | Snapshots | No | `VIEW SERVER STATE` | Always on |
| Oracle | `V$SQLSTATS` | Snapshots | Disk, locks, memory (concurrency), network (cluster) | `SELECT_CATALOG_ROLE` | Always on |
| PostgreSQL family | `pg_stat_statements` | Snapshots | Disk only, with `track_io_timing = on` | `pg_read_all_stats` to see other users' statements | `shared_preload_libraries = 'pg_stat_statements'` (needs a restart) and `CREATE EXTENSION pg_stat_statements` |
| MySQL | `events_statements_summary_by_digest` | Snapshots | Lock time | `SELECT` on `performance_schema` | `performance_schema = ON` and a restart |
| MariaDB | `events_statements_summary_by_digest` | Snapshots | Lock time | `SELECT` on `performance_schema` | `performance_schema = ON` (off by default) and a restart |

- **PostgreSQL family**: PostgreSQL, TimescaleDB, AlloyDB, Cloud SQL, Aurora
  PostgreSQL, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry and Greengage.
  **MySQL** includes Aurora MySQL and Cloud SQL for MySQL.
- **SQL Server**: the plan cache only has what the server still holds, so
  evicted plans are missing.
- **Oracle**: only what is still in the shared pool. DBine never reads AWR or
  ASH, which need a paid pack.
- **MySQL, MariaDB**: the reads are rows examined. When the statement summary
  is full, a notice says so (`performance_schema_digests_size`). CPU time is
  shown only when the server measures it.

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
