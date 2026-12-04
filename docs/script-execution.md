# Script execution

A script with several statements runs statement by statement, with the
server's messages in order and live, the error on its line and the tab's
session intact. It applies to all engines that run text. The per-engine
differences are in
[`engine-support.md`](engine-support.md#script-execution).

## How the script is split

DBine splits the text with a single lexer, configured with the engine's
dialect. A `;` inside a comment, a quoted string, a quoted identifier or a
body (`$$ … $$`, `BEGIN … END`) never splits.

Block comments nest where the server nests them: PostgreSQL, SQL Server,
Sybase, ClickHouse and Db2 (LUW, IBM i and z/OS; checked live on Db2 LUW
12.1). There `/* a /* b */ c */` is a single comment, and what it holds
never runs: in `VALUES 1 /* off /* note */ ; DROP TABLE t; */` only
`VALUES 1` runs. An unclosed nested comment runs to the end of the script,
as on the server. On the other engines the first `*/` ends the comment. The
editor's parameters, name lookups and suggestions, and the grid's detection
of the table a query reads, read comments the same way.

The ODBC engines get a procedure, function, trigger, view, package, type or
module definition as written, comments included, so the source the server
stores (and the explorer shows) keeps them. Their other statements are
sent as before, with their comments taken out (Teradata's, and batches
ended by `GO`, go as written).

Each engine also has its own terminator, which DBine understands:

| Terminator | Engines | What it does |
|---|---|---|
| `GO` and `GO N` | SQL Server, Azure SQL, Babelfish, ODBC with T-SQL | Ends a batch. `GO N` repeats it N times. `GO 0` runs nothing and gives the error `GO: invalid repeat count` on its line. A `GO` inside a comment or a string doesn't split. |
| `DELIMITER` | MySQL and family | Changes the terminator; routine bodies stay whole. Manticore has no `DELIMITER`. |
| `/` on a line | Oracle | Ends a PL/SQL unit (`BEGIN`, `DECLARE`, `CREATE PROCEDURE`, function, package, trigger, type, query with `WITH FUNCTION`). Other statements end with `;` or `/`. |
| `SET TERM` | Firebird | Changes the terminator. Bodies (`EXECUTE BLOCK`, `CREATE OR ALTER`, packages) also run without it. |
| `--#SET TERMINATOR` | Db2 | Changes the terminator. |
| `$$`, `$tag$` | PostgreSQL and derivatives, DuckDB | Dollar-quoted bodies, with or without a tag. |

PostgreSQL and compatibles also split the script with psql's rules
(metacommands, `COPY` rows): see
[psql scripts](engine-support.md#psql-scripts-in-postgresql-and-compatibles).

## Continue on error

Each tab has the **Continue on error** switch. Off, the script stops at the
first statement with an error; on, it goes on with the next one. The initial
value depends on the engine:

- **Continues:** SQL Server, Babelfish, Oracle, PostgreSQL and derivatives
  (except CockroachDB), SQLite, Firebird, Cassandra, ScyllaDB, Couchbase,
  Redis, Valkey and Elasticsearch.
- **Stops:** the MySQL family, CockroachDB, ClickHouse, Flight SQL, Trino and
  Presto, MongoDB, Neo4j, etcd, Cosmos DB and CouchDB.

A fatal error ends the script even if the switch is on: in SQL Server,
severity 20 or higher (the server closes the connection, DBine opens another
and warns that the session state was lost); in MySQL, errors 1053, 1927 and
4031; in PostgreSQL, `\connect`. Cancelling also ends the script.

Engines that receive the **entire script in a single request** ("All the text
at once" mode: Snowflake, BigQuery, InfluxDB 2 with Flux and the ODBC ones
that need that mode) can't continue after an error, because the next
statement was never sent separately. The switch has no effect there.

A syntax error that prevents splitting the text (an unclosed quote in Redis,
an invalid line in Elasticsearch or MongoDB) rejects the whole script before
running anything.

## Messages

The **Messages** tab shows, in the order the server produced them and while
the script runs, not at the end:

- Server warnings and information: `PRINT`, `RAISERROR` up to severity 10,
  PostgreSQL's `NOTICE` / `WARNING` / `INFO`, Oracle's `DBMS_OUTPUT`, MySQL's
  `SHOW WARNINGS`, Neo4j notifications.
- A count per statement (`N rows affected`, the command tag) and the time it
  took.
- Errors, with the engine's code (`Msg 50000`, `ORA-`, SQLSTATE, MySQL
  number, gRPC code, Trino or Athena error name…), the server's text and the
  **script line**. The line is a link: one click takes the cursor there. When
  the server gives the position within the statement (syntax errors), the
  line is exact; if it doesn't, it's the first line of the statement.

## Run the statement under the cursor

`Cmd+Shift+Enter` (macOS) or `Ctrl+Shift+Enter` runs only the statement where
the cursor is, delimited with the same lexer rules (a `;`, a `GO` batch, a
PL/SQL block); with the cursor between two statements, the one before it.
Engines whose statements don't end in `;` (Redis and etcd, MongoDB, the
Elasticsearch, OpenSearch, Solr, Qdrant, Chroma, Pinecone, Milvus, Weaviate, Faiss, HelixDB and CouchDB consoles, Ahnlich and Ahnlich AI (a command ends at a `;` or its line), Cassandra, Neo4j, Cosmos
DB, InfluxDB 1, DynamoDB, KDB+) are cut as their execution cuts them:
[Statements on other engines](query-editor.md#statements-on-other-engines).
The lens above each statement (**▶ Run**)
runs it with a click. Running part of a script, named results and changing
these keys:
[Query editor](query-editor.md#running-part-of-a-script).

## Transactions

Each tab has an **Auto** mode (each statement commits by itself) or
**Manual**. With manual transactions:

- An indicator next to the editor shows the state: no transaction, open or
  failed (when the engine leaves it unusable).
- **Commit** and **Roll back** close the transaction. Committing a failed
  transaction is rejected; rolling back works.
- If you close the tab, or change the tab's database, with a transaction
  open, DBine warns first.
- Manual mode doesn't skip the [confirmations](#confirmations): a change on
  a production database asks even inside an open transaction, and so does
  DDL the engine commits on its own (MySQL, MariaDB, Oracle). `COMMIT` and
  `ROLLBACK` never ask.
- In Oracle, going back from Manual to Auto commits what's pending.

Which engines offer it and how, in
[`engine-support.md`](engine-support.md#script-execution).

## Confirmations

Before an editor run, nothing runs until you confirm, in two cases:

- **Destructive statements, on every connection.** A `DROP` (of a table, a
  view, a schema, a database or any other object), a `TRUNCATE`, and an
  `UPDATE` or `DELETE` without `WHERE` ask with **Run anyway** or
  **Cancel**. Only statements count, cut by the engine's own splitter: the
  text of a comment, a string, a `PROMPT` line or the body of a routine or
  trigger (it runs when it's called) isn't flagged, and neither is `ALTER
  TABLE … DROP COLUMN`, `GRANT DROP` or PostgreSQL's `ON COMMIT DROP`. A
  PostgreSQL `DO` block runs now, so the `DROP` or `TRUNCATE` in its body
  asks; in a T-SQL batch, a `DROP TABLE` after an `ALTER` is a statement of
  its own. It applies to SQL and CQL engines; the other consoles have no
  `DROP` or `TRUNCATE` statement (their deleting commands ask on
  production, below). Notebook cells get this check too.
- **Production, any change.** On a production database every run that has a
  statement changing data or structure asks once, before anything runs: an
  editor run, and each notebook cell run. A
  database is production when its connection has a production tag (`prod`,
  `production`, `prd`, `produccion` or `producción`, any case) or when a
  project binds it to an environment that asks before running
  (`confirm_run`).
  - The dialog names the connection and the database and lists the first
    line of each statement that changes something, with the destructive ones
    marked; **Run** runs the whole script as it was sent. No typing is
    needed. One dialog covers both cases.
  - The dialog opens with no button selected, and Enter never runs: not the
    key press that started the run (⌘/Ctrl+Enter in the editor, Enter on
    **Run**), not even held down, and not a second Enter. Click **Run**, or
    Tab to it and press Enter or Space; Esc cancels. No confirmation in DBine
    takes the key press that opened it.
  - What counts as a change: on SQL and CQL engines, every statement the
    read-only guard wouldn't let through (`INSERT`, DDL, `EXEC` or `CALL`,
    PL/SQL blocks…), each one listed, also inside a T-SQL batch; on the
    other engines, every command that isn't one of the reads its read-only
    mode allows. Whatever DBine can't tell is a read asks. Per engine:
    [`engine-support.md`](engine-support.md#run-confirmations).
  - Declaring a variable or a cursor (`DECLARE @d date = GETDATE()`),
    setting a session option (`SET NOCOUNT ON`, `SET SERVEROUTPUT ON`, `SET
    search_path …`), control flow (`IF`, `WHILE`, `BEGIN TRY`), `PRINT` and
    T-SQL cursor steps (`OPEN c`, `FETCH`, `CLOSE`) don't ask, but only in
    their own complete form and when they hide no write: whatever follows
    them in a T-SQL batch is read as a statement of its own (`SET NOCOUNT
    ON` ⏎ `ADD SIGNATURE …` asks, under `ADD`). The session options are an
    allow-list (T-SQL's options, variables, `SET TRANSACTION`, `SET ROLE`,
    `SET NAMES`, `SET TIME ZONE`, session variables, SQL*Plus settings); any
    other SET asks, such as `SET GLOBAL`, `SET PASSWORD`, Firebird's `SET
    GENERATOR`, DB2's `SET INTEGRITY` or MariaDB's `SET STATEMENT … FOR`.
  - An Oracle PL/SQL block asks as a whole.
  - `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `BEGIN` or `START TRANSACTION` never
    ask when they're the whole statement; next to another one in the same
    batch (`BEGIN TRAN` ⏎ `EXEC(…)`), that one still asks, and so does a
    block that holds statements (`BEGIN … END`, `BEGIN BATCH`).
  - Manual transactions aren't exempt: each run that changes something asks.
  - **Don't ask again in this tab** turns the production question off for
    that tab (a query tab, or a notebook) on that connection and database,
    until it closes; moving the tab to another database asks again. It
    holds only when you answer **Run**. A destructive statement still asks
    there.
  - A read-only connection never asks: it can't change anything.
  - A project environment that already asked before the run isn't asked
    about twice.
  - The tab shows the production marking: see
    [query-editor.md](query-editor.md#production-marking).

The same production rule applies to the scripts DBine runs for you on a
production database: **Sync** in Compare schemas, **Drop index…** (and
disabling or enabling an index), **Run** in an ER diagram's script, the table
designer and **Rename…**. Nothing runs until it's confirmed: Compare schemas,
Drop index and the ER diagram show the same dialog, with every statement of
the script (a sync changes structure), and **Don't ask again in this tab**
holds for that compare or diagram tab and its connection and database
([er-diagram.md](er-diagram.md#script-and-run)). The table designer and Rename ask you to
type the object's name instead, and that counts as the confirmation.

## `USE` and changing database

A `USE` (or its equivalent: `ALTER SESSION SET CURRENT_SCHEMA` in Oracle,
`SELECT n` in Redis, `:use` in Neo4j, `USE` in MongoDB and Cassandra) changes
the tab's database: the tab shows it and follows it in later runs, without
reconnecting.

## Cancel

Cancel uses each engine's native mechanism and **keeps the session**: the
`SET`s, the temporary tables and the transaction continue. The script stops
and the next statement doesn't run, even if "Continue on error" is on.

Two exceptions, where cancelling closes the tab's session and the state (open
transaction, schema or `SET`) is lost:

- **Oracle:** it cancels by killing the session from another connection
  (`ALTER SYSTEM KILL SESSION`); the client has no interrupt call. It needs
  the `ALTER SYSTEM` privilege; without it, the cancellation is only recorded
  in the log.
- **Babelfish:** it cancels with a verified `KILL` of the backend, and the
  app opens a new session.

SQL Server cancels with a TDS attention and keeps the session.

## Query protocol (PostgreSQL)

Some gateways and proxies in front of a PostgreSQL only accept the simple
query protocol: they reject the extended one (prepared statements and
parameters) with an error like `0A000 Extended query protocol is not
supported by this gateway`. PostgreSQL-family connections have, in the
advanced section, **Query protocol**:

- **Automatic** (default): on connecting, DBine tries the extended protocol;
  if the server rejects it, the session continues on a new connection with
  the simple one, with nothing to configure.
- **Simple protocol only**: forces it, for a gateway that detection doesn't
  recognize.

With the simple protocol the editor and the explorer work the same, with two
differences: results don't show each column's type, and bulk transfer, data
comparison and table cloning aren't available (they need the extended
protocol) and say so when attempted.

## Contract (drivers)

Everything comes in through `crates/dbine-driver`, with default values that
keep the previous behavior:

- `Driver::script_dialect()`: the lexer's dialect (generic, PostgreSQL,
  MySQL, T-SQL, Oracle, Firebird, Db2).
- `Driver::split_script(text)`: the driver's own split; by default it uses
  the dialect's lexer. It returns `ScriptStatement { text, start, end, line,
  kind, repeat }` units, with `kind` in `Sql`, `Block`, `Batch` or
  `ClientCommand`.
- `Driver::script_mode()`: `PerStatement`, `Batches` or `Whole` (default).
- `Driver::script_defaults()`: `continue_on_error` and `confirm_unsafe_dml`.
- `Driver::supports_manual_transactions()` and, in `Session`,
  `transaction_state`, `set_autocommit`, `commit` and `rollback`.
- Results: `StatementResult` with `offset`, `line`, `tag` and `elapsed`;
  ordered messages `{level, text, code, line, statement}`; a statement's
  errors are `Error::Statement(ScriptError { message, code, sqlstate, offset,
  line, fatal })`.
- `QueryOutcome.database`: the database the session ended up in after a
  `USE`.

Plugin hosts answer the driver's own split with the `SplitScript` call; an
older host replies `Unsupported` and the app splits with the dialect.
