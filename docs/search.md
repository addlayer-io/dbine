# Search in database

Searches for a text in the **names** of a database's objects, in **column
names** and in the **code** of views, procedures, functions and triggers.
It's useful to know where a table, a column or a function is used before
changing it. Its **Data** mode looks for a value in the tables' data
instead: see [Find a value in the data](#find-a-value-in-the-data).

## Where it is

Right-click a **database** › **Search in database…**. It opens in its own tab
(**Search**).

## What can be searched

- The **text** to search for.
- **Names:** the names of objects (tables, views, routines…) **and column
  names**. A column appears with its table and its type.
- **Code:** the text of the definitions of objects that have code. Tables
  aren't part of the code search (their definition is a DDL the engine
  generates, not code someone wrote); their names are. Power BI's tables are:
  their definition is their partitions' Power Query (M) and their calculated
  columns' DAX, so a search finds, for example, the tables that read
  `indicadores_directorio.medidas`. A driver marks such a kind as written code
  (`ObjectKindInfo::written`).
- **Match case** and **Whole word** (the text can't be inside a longer
  identifier: `id` doesn't match `user_id`).
- **All types**, or a filter by object type (and **Columns**).

## The results

Results are grouped by object, in the order they are found, and arrive **as
the search progresses**, with progress (**Checking N of M objects**). For
each object you see whether it matched in the name (**in the name**) and the
lines of code that match, with their line number.

- A click on a result opens the object: its **definition** if it has code,
  its data if it is a table or collection, or its structure. A click on a
  column opens the **structure of its table**.
- The search can be **cancelled**: partial results stay, with **Cancelled:
  partial results**.
- It stops at a maximum of 2,000 results (**Stopped at the maximum number of
  results**).
- Objects whose code couldn't be read (for example, for lack of permissions)
  are counted separately (**N objects could not be read**); they don't stop
  the search.
- It shows how many definitions were checked.

The search runs on its **own read-only session**: the explorer stays free in
the meantime.

## Find a value in the data

The **Objects** / **Data** switch at the top of the tab changes what is
searched. **Data** looks for a value in the data of every table in scope: a
customer's name, an email, an id, a date. The tab remembers the mode.

### What can be set

- The **value** to look for. The search starts with **Search** or Enter,
  never while typing.
- **Exact**, **Contains** (the default) or **Starts with**.
- **Match case**: off by default, so `acme` finds `ACME`.
- The scope:
  - the **schemas** (all by default, on engines that have them);
  - **Filter tables**: text the table's name contains, ignoring case;
  - the column types: **Text**, **Numbers**, **Dates**, **UUID** and
    **JSON**, all on by default.
- **Max per table**: 100 values by default, from 1 to 1,000.
- **Time per table (s)**: 30 seconds by default, from 1 to 600.

Views aren't searched: their rows come from the tables, which are.

### Which columns each value searches

- **Text** columns: always.
- **Number** columns: only when the value is a number. **Exact** compares
  numbers (`42` finds `42.0`); **Contains** and **Starts with** compare the
  number as text (`42` finds `1420`).
- **Date** columns: only when the value is a date. `2024-01-05` finds that
  day, `2024-01-05 10:15` that minute and `2024-01-05 10:15:30` that second.
- **UUID** columns: with **Exact**, when the value is a whole UUID (32
  hexadecimal digits, with or without dashes); with the other modes, when it
  could be part of one (hexadecimal digits and dashes, at least 4).
- **JSON** columns: always, and always as **Contains** in the JSON text,
  whatever the mode.
- **Binary columns are never read** (BLOB, `bytea`, `varbinary`, `RAW`…), nor
  arrays, vectors, booleans or geometries.

### Production connections

On a connection tagged as production (or a database bound to a project
environment that asks before running), DBine first says that the search will
read the data of every table in scope, one query per table, and asks whether
to go on. **Cancel** searches nothing.

### The results

- Results arrive **table by table**, with progress (**Checking N of M
  tables**), grouped by table in the order they are found. Each line shows the
  column and the value, with the searched text marked. A long value is cut to
  200 characters around the match.
- A table that reached **Max per table** shows its count with a `+`
  (`100+`): it may hold more.
- The whole search stops at **10,000 values** (**Stopped at 10,000
  values**).
- A table that takes longer than **Time per table** is stopped and skipped,
  and the search goes on with the next one. Skipped tables are listed at the
  end as **skipped (time)**, or **skipped (error)** when the engine refused
  the query; hover over one to see why.
- The search can be **cancelled**, also while it connects: partial results
  stay.

### Opening a result

A click on a value opens the table's data with the grid's column filters set,
so the filter is visible and can be cleared:

- on the whole value, by equality, for text, number and UUID columns;
- otherwise (a cut value, a date, JSON), on the row's primary key when the
  table has one;
- otherwise, for a date, on the day, minute or second searched (the cell
  may be any moment in it);
- otherwise on the searched text, with the search's mode.

A click on the table's name opens its data without a filter.

### Key-value engines

On engines that search by key (Redis, Valkey, Dragonfly, etcd), **Data**
searches the values of the keys matching **Key pattern** (every key when
empty), instead of schemas, tables and column types. Redis-family engines read
string values and hash fields. At most 100,000 keys are read, whatever their
type, and 10,000 fields of one hash; past those, or past **Max per table**
values, the status line says the search stopped before reading every key.
Past the time limit, the keys read so far are shown and the rest is listed as
skipped (time). A click on a result opens the key.

### How it searches

The search runs on its **own read-only session**. Each engine searches in
one of three ways:

- its **own search**, where it has one (Elasticsearch and OpenSearch,
  MongoDB, Couchbase, Cosmos DB, the key-value and the vector engines);
- **one SQL query per table** that checks every candidate column at once. The
  value is always data, never SQL: it's sent as a parameter or as the engine's
  own escaped literal, and `%` or `_` in it match only themselves;
- through the **grid's server-side filters**, one query per candidate column,
  on the other engines that filter on the server.

Which path each engine takes, and the engines that can't search their data,
are in
[`engine-support.md`](engine-support.md#find-a-value-in-the-data).

Command: `search_values`, with the `value-search-progress` event and
cancellable with `cancel_query` on `search:<searchId>`. See
[`api-commands.md`](api-commands.md).

## Engine particularities

- **Columns** are searched using the database structure
  (`database_schema`). If the engine doesn't offer it, the search continues
  with names and code.
- **Code** is read in two ways, with the same result:
  - **Through the engine's catalog, in a single query**, filtered on the
    server: PostgreSQL and its family, SQL Server, Oracle, SAP HANA,
    Firebird, ClickHouse, Snowflake, BigQuery, Databricks and the ODBC
    profiles that implement it.
  - **Object by object**, asking the engine for each one's definition, with
    progress and partial results: the rest of the engines, and the variants
    of the above whose code can only be requested one at a time.
- Engines whose object types have no definition (no code to read) search only
  names and columns.

## Contract

It uses these `Session` methods:

- `list_objects` and `database_schema` (names and columns);
- `definition` (an object's code) and, optionally,
  `search_code(&CodeSearch) -> Option<CodeSearchReport>`: the search in the
  engine's catalog in one query. By default it returns `None` and the search
  is done object by object. Lines are compared with the same rule
  (`line_matches`), so both paths give the same results.

Command: `search_database`, with the `code-search-progress` event and
cancellable with `cancel_query` on `search:<searchId>`. See
[`api-commands.md`](api-commands.md).
