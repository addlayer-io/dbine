# Code quality

While you write in the query editor, DBine flags what usually causes
problems: slow queries, unexpected results or changes that affect more rows
than you think. The analysis is **text-only**: it doesn't query the database
or touch the connection. The one exception is **Check syntax**, which you
run on demand: it asks the server to parse the text without running it
([Syntax errors](#syntax-errors)).

## Where it is

- **In the editor:** problems are marked in the gutter and underlined.
  Hovering a mark shows the message, why it matters and how to fix it, and
  the rule id.
- **View problems:** the editor toolbar button (with the count, for example
  **3 problems**, or **No problems**) opens the **Script problems** list, with
  each one's line. **Configure rules…** opens the settings.
- **Settings › Code quality:** the **Check the code as I write** switch and
  one switch per rule. **Turn all on** turns back on the ones you turned off.

If the analysis is off, or the tab's connection can't be analyzed (for
example, a driver that isn't installed), the editor marks nothing and the
**View problems** button doesn't appear.

## What is flagged

Each problem has a **severity**:

- **Error:** almost always a human mistake, such as a write without a filter.
- **Warning:** usually gives slow or unexpected results.
- **Suggestion:** a style or maintenance improvement.

What's inside a quoted string, a comment or a quoted name is **never
flagged**: each engine has its own lexical analyzer that recognizes them.

The switches are stored in DBine's settings, on this machine: `lint.enabled`
and the `lint.disabled` list of turned-off rules.

## Syntax errors

### Underlined while typing

On the SQL engines with a parser grammar, the analysis also reads each
statement with that engine's grammar and underlines where the parser
stopped (rule `syntax`, an error). It runs with the rest of the analysis,
600 ms after you stop typing, and never asks the server. Which engine uses
which grammar, and which have none, is in
[`engine-support.md`](engine-support.md#syntax-check).

A statement is underlined only when DBine is sure the parser reads it as
the engine does:

- **Checked:** queries (`SELECT`, `WITH`), `INSERT`, `UPDATE`, `DELETE`,
  `DROP TABLE`, `DROP VIEW`, `DROP INDEX`, and a plain `CREATE VIEW … AS`
  query (with `OR REPLACE`, `OR ALTER` or `TEMP`), cut by the engine's own
  splitter.
- **Not checked:**
  - `CREATE` and `ALTER` of tables and indexes, on every engine: each
    engine's column types and table, index and partition options go beyond
    what the parser follows. The server reports their errors when the
    statement runs.
  - Routines, triggers, `DO` blocks and anything holding `BEGIN`; a view
    with options before or after its query.
  - On SQL Server, a batch with control flow or a procedural statement
    (`IF`, `WHILE`, `DECLARE`, `EXEC`, `PRINT`…), a `SET` of a variable or
    an option, a CLR type's method (`geography::Point(…)`), a table hint
    (`WITH (TABLOCK)`) or a compound assignment (`+=`).
  - On MySQL, a statement with a versioned comment (`/*!…*/`, `/*M!…*/`),
    which the server runs and the parser skips.
  - On DuckDB, `TIMESTAMP_NS`, `TIMESTAMP_MS` and `TIMESTAMP_S` literals.
  - A statement over 256 KB, and the rest of a script once the statements
    parsed add up to 4 MB.
  - Anything at or after a construct the parser doesn't follow, although
    it's valid SQL of the engine: time travel (`AS OF`, `FOR SYSTEM_TIME`),
    `FOR NO KEY UPDATE`, `IS JSON`, `GROUP BY DISTINCT`, `WITH ROLLUP`,
    `INTO OUTFILE`, `NEXT VALUE FOR`, T-SQL's `TOP` in `DELETE`, `UPDATE`
    and `INSERT` and its join hints, MySQL's multi-table `UPDATE`,
    ClickHouse's `GLOBAL` and `WITH 1 AS x`, `ASOF` joins, DuckDB's and
    ClickHouse's sampling, PostgreSQL's XML functions and `ORDER BY …
    USING`, Oracle's `(+)`, and the like.
  - The engines that add a grammar of their own to PostgreSQL's or MySQL's
    (CockroachDB, MariaDB, TiDB…) get no parser at all.
- `{{parameters}}` are read as names of the same length, and an error on
  one, or on a parameter marker (`?`, `:name`, `@name`, `$1`), isn't
  reported. Neither is a nesting deeper than the parser's limit or a
  construct the parser says it doesn't support.

The tooltip leads with **Syntax error near «…»**, then shows the parser's own
words. To turn it off: Settings › Code quality › **Syntax errors**; the
statements are then not parsed at all.

### Check syntax on the server

**Check syntax** asks the tab's server to parse the selection, or the whole
text, without running any of it. It's in the editor toolbar, the editor
menu (right-click › **Check syntax**), the command palette and ⌘⇧K
(Ctrl+Shift+K on Windows and Linux).

- How each engine parses without running (`SET PARSEONLY`, a protocol
  prepare, `EXPLAIN`, a dry run…) and which statements it sends is in
  [`engine-support.md`](engine-support.md#check-syntax-on-the-server).
  Most engines parse queries and DML only. `CREATE` and `ALTER` of tables
  and indexes are parsed only where the check is a pure parse: SQL Server
  (`SET PARSEONLY`), ClickHouse and Timeplus (`EXPLAIN AST`) and BigQuery
  (a dry run). DDL is never run to check it, not even inside a rolled-back
  transaction: a `CREATE INDEX` would really build on the table.
- It reports syntax errors only. A name that doesn't exist is for the
  `unknown-table` and `unknown-column` warnings.
- Nothing runs, so a production connection asks nothing. The check uses a
  read-only session of its own, closed afterwards.
- Each error is underlined where the server says (rule `syntax-server`),
  with the server's own message in the tooltip. The marks go away on the
  next edit, and they show even with **Check the code as I write** off.
- The message says how many errors the server found, or that it found none,
  and how many statements it **didn't verify**: the ones it didn't parse
  (DDL on most engines, blocks). A statement is verified only when the
  server says it parsed it. An older driver host or Bastion doesn't say,
  and then DBine counts as not verified the blocks, `CREATE` and `ALTER` of
  tables and indexes, and, except in SQL Server batches, every statement
  that isn't a query or DML, unless the server marked an error in it.
- It sends statements for 30 seconds at most, one round trip each; the
  ones left come back as not verified (time), with what was checked. A
  server that doesn't answer within 60 seconds fails the check. A text with
  more than 1,000 statements is refused: select a part.
- A statement the check leaves out on purpose gets a mark saying why, and
  the message counts it: on SQL Server, a batch that could switch
  `PARSEONLY` off (it names `PARSEONLY`, `NOEXEC`, `FMTONLY` or `SHOWPLAN`
  anywhere, even with invisible characters between the letters, or holds a carriage return without a line feed or a space-like
  Unicode character); on every engine, the statements left when the time
  runs out.
- On an engine without it (or an older driver host or Bastion), it says the
  check isn't available for that engine.

## Rules

Each engine gets the rules of its family. The groups are the ones in the
settings.

### All SQL engines

| Rule | Severity | Detects |
|---|---|---|
| `syntax` | Error | A statement the engine's parser can't read, on the engines with a parser grammar ([Syntax errors](#syntax-errors)). |
| `select-star` | Suggestion | `SELECT *`. Also in CQL. |
| `dml-without-where` | Error | `UPDATE` or `DELETE` without `WHERE`. Also in CQL. |
| `not-in-subquery` | Warning | `NOT IN (subquery)`: a single `NULL` in the subquery leaves the result empty. |
| `leading-wildcard` | Warning | A `LIKE` pattern that starts with a wildcard, which can't use an index. Also in CQL and in the search consoles. |
| `function-on-column` | Warning | A function applied to a column in the `WHERE`, which prevents using its index. |
| `equals-null` | Warning | `= NULL` or `<> NULL`, which is never true. |
| `order-by-ordinal` | Suggestion | `ORDER BY 2`: orders by the column's position. |
| `order-by-random` | Warning | A random order (`RANDOM()`, `NEWID()`…) that sorts the whole table. |
| `implicit-cross-join` | Warning | A `FROM` table separated by a comma and with no condition relating it: Cartesian product. |
| `insert-without-columns` | Warning | `INSERT` without a column list. |
| `distinct-group-by` | Suggestion | `DISTINCT` together with `GROUP BY`. |
| `union-distinct` | Suggestion | `UNION` where `UNION ALL` would avoid sorting or building a hash. |

### SQL Server, Azure SQL, Fabric and Sybase

| Rule | Severity | Detects |
|---|---|---|
| `nolock` | Warning | `NOLOCK` or `READ UNCOMMITTED`: reads uncommitted data. |
| `cursor` | Suggestion | Cursors, which process one row at a time. |
| `set-rowcount` | Warning | `SET ROWCOUNT`, which stays active in the session and is deprecated for `INSERT`, `UPDATE` and `DELETE`. |
| `global-identity` | Warning | `@@IDENTITY`, which can return the identity generated by a trigger. |
| `sp-prefix` | Warning | Procedures with the `sp_` prefix, the one for system procedures. |
| `set-nocount` | Suggestion | A procedure without `SET NOCOUNT ON`. |

### PostgreSQL family

| Rule | Severity | Detects |
|---|---|---|
| `for-update-wait` | Suggestion | `FOR UPDATE` that waits for the lock, without `SKIP LOCKED` or `NOWAIT`. Also in MySQL and Oracle. |
| `serial-identity` | Suggestion | `serial` instead of `GENERATED … AS IDENTITY`. |

### MySQL family

| Rule | Severity | Detects |
|---|---|---|
| `for-update-wait` | Suggestion | See above. |
| `group-by-nonaggregated` | Warning | A column that is neither in the `GROUP BY` nor inside an aggregate function. |

### Oracle

| Rule | Severity | Detects |
|---|---|---|
| `for-update-wait` | Suggestion | See above (in Oracle `WAIT n` is also suggested). |
| `rownum-order-by` | Warning | `ROWNUM` with `ORDER BY` in the same block: it's cut before sorting. |
| `outer-join-plus` | Suggestion | The `(+)` outer join syntax. |

### InfluxDB (InfluxQL and SQL)

| Rule | Severity | Detects |
|---|---|---|
| `delete-without-time` | Warning | `DELETE` without a condition on `time`. |
| `drop-series` | Warning | `DROP SERIES` or `DROP MEASUREMENT`, which delete all the history. |

### Cassandra, ScyllaDB and Amazon Keyspaces

In addition to `select-star`, `dml-without-where` and `leading-wildcard`:

| Rule | Severity | Detects |
|---|---|---|
| `allow-filtering` | Warning | `ALLOW FILTERING`, which scans the partitions. |
| `no-partition-key` | Warning | A `SELECT` without `WHERE`: it reads all the partitions. |
| `batch-partitions` | Suggestion | A `BATCH` that writes to several tables or partitions. |

### MongoDB, FerretDB and DocumentDB

| Rule | Severity | Detects |
|---|---|---|
| `write-all` | Error | A write without a filter, or with one that matches everything. Also in the search consoles, etcd, Qdrant, Pinecone, Weaviate, Ahnlich and HelixDB. |
| `where-operator` | Warning | `$where`, which runs JavaScript per document. |
| `unanchored-regex` | Warning | A regular expression that doesn't start with `^`. Also in CouchDB. |
| `read-all` | Suggestion | A read without a filter. Also in CouchDB, etcd, Chroma, LanceDB and HelixDB. |

### CouchDB

`unanchored-regex` and `read-all`.

### Elasticsearch, OpenSearch and Solr

`leading-wildcard` and `write-all`.

### Vector databases

Each vector database gets rules for its own requests or statements. A rule
flags only what the engine really does: what a server refuses or bounds by
itself isn't flagged, and that was checked against Qdrant, Chroma 0.5.23,
0.6.3 and 1.x, Milvus 2.6, Weaviate, Pinecone Local and HelixDB v0.0.19
containers (Ahnlich's and LanceDB's from their languages as DBine's drivers
read them). The rule they share is `drop-collection` (Warning): deleting a
whole collection, index, namespace, store, table or label, with all its
records.

#### Qdrant

| Rule | Severity | Detects |
|---|---|---|
| `write-all` | Error | A write whose `filter` matches every point: `{}` or only empty clauses (`{"must": []}`), in `points/delete`, `points/payload` (set and overwrite), `points/payload/delete`, `points/payload/clear`, `points/vectors/delete` and the operations of `points/batch`. |
| `drop-collection` | Warning | `DELETE /collections/<collection>`. |

Not flagged: a `points/delete` without `points` or `filter`, which Qdrant
refuses, and reads without a limit: `points/scroll`, `points/query` and the
other searches return 10 by default. Deleting a payload index or a snapshot
keeps the points.

#### Chroma

| Rule | Severity | Detects |
|---|---|---|
| `read-all` | Suggestion | `POST /collections/<collection>/get` without `limit`, `ids`, `where` or `where_document`: it returns every record. |
| `drop-collection` | Warning | `DELETE /collections/<collection>`, and `DELETE /databases/<database>`, which deletes its collections. Also with the full path (`/api/v2/tenants/<tenant>/databases/…`). |

Not flagged: a `delete` without `ids` or `where`, which Chroma refuses (0.5
and 0.6) or runs without deleting anything (1.x), and `query`, whose
`n_results` defaults to 10.

#### Milvus

| Rule | Severity | Detects |
|---|---|---|
| `drop-collection` | Warning | `collections/drop`, and `partitions/drop`, which deletes the partition's entities. |

Not flagged: an `entities/delete` with an empty, missing or always-true
filter, which Milvus refuses ("delete plan can't be empty or always
true"); `indexes/drop`, which keeps the data; `databases/drop`, which Milvus
runs only on an empty database; and `entities/query` and `entities/search`
without `limit`, which return 100.

#### Pinecone

| Rule | Severity | Detects |
|---|---|---|
| `write-all` | Error | `vectors/delete` or `documents/delete` with `deleteAll` (`delete_all`) or an empty `filter` (`{}`), and `vectors/update` or `documents/update` with an empty `filter`. |
| `drop-collection` | Warning | `DELETE /indexes/<index>` and `DELETE /indexes/<index>/namespaces/<namespace>`. |

Not flagged: a delete without `ids`, `filter` or `deleteAll`, which deletes
nothing, and reads: `query` requires `topK` and `vectors/list` returns 100.

#### Weaviate

Its console's three forms: gRPC's `SEARCH` and `AGGREGATE`, GraphQL and REST.

| Rule | Severity | Detects |
|---|---|---|
| `write-all` | Error | `DELETE /v1/batch/objects` whose `where` is `Like "*"`, Weaviate's way to match every object. |
| `drop-collection` | Warning | `DELETE /v1/schema/<Collection>`, and its tenants with their objects, `DELETE /v1/schema/<Collection>/tenants`. |
| `model-call` | Suggestion | A search that makes Weaviate call a model module, which its provider bills: in GraphQL `nearText`, `hybrid` without its own `vector`, `ask`, `nearImage` and the other media searches, and the `generate` and `rerank` fields; in a `SEARCH` the same fields (`nearText`, `hybridSearch`, `generative`, `rerank`…); and REST's search API (`/v1/search/<Collection>/near-text`, `hybrid`…). |

Not flagged: a batch delete without `where`, which Weaviate refuses ("empty
match.where clause"), and reads: GraphQL, gRPC and REST apply the server's
default limit. The bodies of other REST requests (an object's properties, a
collection's settings) aren't read for model calls.

#### Ahnlich and Ahnlich AI

Their own lexical analyzer: one command per line or between `;`, which goes
on while a parenthesis, bracket or brace is open; `"…"` values; `#` comment
lines.

| Rule | Severity | Detects |
|---|---|---|
| `write-all` | Error | `CLEARSTORE`, which empties a store; the AI proxy's `PURGESTORES`, which drops every store; and a `DELPRED` whose condition holds for every entry: only `OR`s, with a comparison and its opposite on the same key (`(a = x) OR (a != x)`, `IN (x, y)` and `NOT IN (y, x)`). |
| `drop-collection` | Warning | `DROPSTORE`, and `DROPSCHEMA`, which drops the schema's stores. |

Not flagged: dropping a predicate or non-linear index (the entries stay),
and reads: `GETSIMN` says how many, and `LISTSTOREENTRIES` returns 100
without `LIMIT`.

#### LanceDB

The rules of all SQL engines (`dml-without-where`, `leading-wildcard`,
`select-star`…), plus:

| Rule | Severity | Detects |
|---|---|---|
| `read-all` | Suggestion | `SELECT * FROM <table>` as the whole statement, without `WHERE`, `LIMIT` or grouping: it reads every row with its vectors. |
| `distance-without-limit` | Warning | `ORDER BY distance(…)` without `LIMIT`: LanceDB searches with its vector index only as `ORDER BY distance(…) LIMIT k`; without it, the query computes the distance of every row and sorts them all. |
| `drop-collection` | Warning | `DROP TABLE`. |

`DROP INDEX` and `DROP TAG` keep the rows and aren't flagged.

#### HelixDB

Its console holds four kinds of unit, cut where the driver cuts them (see
[query-editor.md](query-editor.md)), and each one gets the rules of its
language:

- **Cypher** statements: the rules of
  [Neo4j, Memgraph and Neptune](#neo4j-memgraph-and-neptune). A statement ends
  at `;` or at a blank line, so each one is checked on its own.
- **SQL** statements (`SELECT`, `INSERT`, `UPDATE`, `DELETE`, `TRUNCATE`):
  the rules of [all SQL engines](#all-sql-engines).
- **Native queries**, the operation tree alone or after `POST /v2/query`:
  HelixDB's own rules, below.
- **Other HTTP requests** (`GET /v2/diagnostics`, `POST /v2/cypher/explain`…):
  none.

The comment lines between units (`#`, `//`, `--`) aren't read.

| Rule | Severity | Detects |
|---|---|---|
| `write-all` | Error | `drop` of every node or every edge (`{"nodes": {"reference": "all"}}`, `{"edges": …}`), `drop_edge` from every node to every node (`"to": "all"`), and `set_property` or `remove_property` on every node or edge, or on every element of a label. |
| `drop-collection` | Warning | `drop` of every element of a label: `nodes_where` or `edges_where` whose predicate is only `$label = "…"` (also within `and` or `or`), or `has_label` over every element. That is how a label is dropped, and a node takes its edges with it. Also `drop_edge_labeled` from every node to every node. |
| `drop-index` | Warning | `drop_index` of a vector, text, equality or range index (`node_vector`, `edge_text`…). The elements stay, but a vector or text search answers `index_not_found`, filters and sorts on the property scan the whole label, and a unique index no longer refuses repeated values. |
| `read-all` | Suggestion | An entry that returns every node or edge, or every element of a label, with no `limit` or `range`. HelixDB's diagnostics list these reads as unbounded scans. |

A selection is followed through the operations that keep every element
(`dedup`, `as`, `store`, `order_by`, `order_by_multiple` and the projections:
`value_map`, `values`, `project`, `edge_properties`, `id`, `label`). A
`limit`, `range`, `where` or `has`, a traversal, ids, a variable or a predicate
on another property make it partial, and partial selections aren't flagged.

Not flagged: what the server refuses (an empty `and` or `or`, and
`drop_edge_by_id` of every edge, `"edges": "all"`); a vector or text search
without `k`, which the server requires; and `count`, `group_count` and the
other aggregates over everything, which return one row. Checked against
HelixDB v0.0.19: each flagged write removed or changed what its rule says,
and `drop_index` kept the nodes.

### Redis, Valkey and Dragonfly

| Rule | Severity | Detects |
|---|---|---|
| `keys-command` | Warning | `KEYS`, which scans all the keys and blocks the server. |
| `flush` | Error | `FLUSHALL` or `FLUSHDB`. |
| `big-read` | Suggestion | A full read of a key (for example `HGETALL`, `SMEMBERS`). |

### etcd

`write-all` and `read-all`.

### Neo4j, Memgraph and Neptune

| Rule | Severity | Detects |
|---|---|---|
| `match-without-label` | Warning | A `MATCH` without a label or properties: it scans all the nodes. |
| `cartesian-product` | Warning | Disconnected patterns, separated by a comma. |
| `detach-delete-all` | Error | `DETACH DELETE` without `WHERE`. |

HelixDB's Cypher statements get them too, each statement on its own (see
[HelixDB](#helixdb)).

### Power BI (DAX)

The DAX best practices from Microsoft Learn
([DAX best practices](https://learn.microsoft.com/dax/best-practices/)) and
the best-practice rules Microsoft publishes for tabular models. DAX has its own lexical analyzer: `"…"` strings, `'Table'` names,
`[Column]` references and `//`, `--` and `/* */` comments.

| Rule | Severity | Detects |
|---|---|---|
| `filter-whole-table` | Warning | `FILTER('Table', …)` as a filter argument of `CALCULATE` or `CALCULATETABLE` (also under `KEEPFILTERS`): it iterates the whole table and filters all its columns. Use a condition on the column (`'T'[c] = 1`) or `KEEPFILTERS('T'[c] = 1)`; to filter by a measure, `FILTER` over a column's values. |
| `error-functions` | Warning | `IFERROR` and `ISERROR`: they force a step-by-step evaluation and hide the model's errors. Use `DIVIDE` for a division, or check the condition first. |
| `divide-operator` | Warning | `/` with a denominator that isn't a constant: in DAX a division by zero or by BLANK gives infinity or NaN, not an error. Use `DIVIDE`. |
| `summarize-extension-columns` | Warning | `SUMMARIZE` with calculated columns (`"Name", expression`): they're evaluated in a hard-to-predict filter context. Group with `SUMMARIZE` and add them with `ADDCOLUMNS`, or use `SUMMARIZECOLUMNS`. |
| `topn-without-order-by` | Warning | An `EVALUATE` whose rows come from `TOPN` (directly, or through `ADDCOLUMNS`, `SELECTCOLUMNS`, `FILTER`, `CALCULATETABLE` or a `VAR … RETURN`) without `ORDER BY`: `TOPN` doesn't sort its result. Only a `TOPN` with an order expression and an N other than `1`: `TOPN(n, 'Table')` takes a sample (the explorer's table browse, the `ev` snippet) and `TOPN(1, …)` gives one row or its ties, so neither has an order to keep. |
| `redundant-calculate` | Suggestion | `CALCULATE` without filters around a measure (it already has an implicit `CALCULATE`), or around another `CALCULATE` whose filters don't depend on the context (column conditions with constants, `ALL`, `REMOVEFILTERS`, `ALLEXCEPT`, `USERELATIONSHIP`, `CROSSFILTER`, `TREATAS` of constants, `KEEPFILTERS` of them). |
| `hasonevalue-values` | Suggestion | `IF(HASONEVALUE(c), VALUES(c), …)`: `SELECTEDVALUE(c, …)` is the same. |
| `unqualified-column` | Suggestion | A column written without its table (`[Amount]` instead of `'Sales'[Amount]`). |
| `qualified-measure` | Suggestion | A measure written with its table (`'Sales'[Total]` instead of `[Total]`). Only with the measure's own table: in `MEASURE '_Measures'[Sales] = SUM('Sales'[Sales])`, `'Sales'[Sales]` is a column. |
| `earlier` | Suggestion | `EARLIER` and `EARLIEST`: a variable before the iterator says the same and reads top to bottom. |

The analysis doesn't read the model, so the two rules about names only know
what the script itself shows: `qualified-measure` knows the measures the
script defines (`DEFINE MEASURE`) with their table, and flags one only
when it's written with that table and the script doesn't use that same
name as a column of it; `unqualified-column` knows the columns it
writes with their table where only a column fits (`DEFINE COLUMN`, the
argument of `SUM`, `VALUES`, `ALL`, `SELECTEDVALUE`, the time intelligence
functions, the grouping columns of `SUMMARIZECOLUMNS`…) and in only one
table. A name the query gives to a new column (`"Region"` in `ADDCOLUMNS`,
`SELECTCOLUMNS`, `SUMMARIZECOLUMNS`…) is referenced without a table and
isn't flagged.

Several of these rules have a rewrite in **Optimize query**
([`query-optimizer.md`](query-optimizer.md#dax-power-bi)).

The rest of the engines (for example InfluxDB 2 with Flux) have no rules.
Which engine gets which group is in
[`engine-support.md`](engine-support.md#code-quality).

## Contract

The analysis **adds no methods to the drivers**. It relies on `DriverInfo`
(`language`, `dialect`, `id`) and on `Driver::script_dialect()`, which already
existed, to choose the analyzer, the rules and the parser grammar. **Check
syntax** is the one driver call: `Session::check_syntax`.

- The analysis is in `src-tauri/src/lint/` (one lexical analyzer per family,
  the rules, and `syntax.rs` with the parser grammars and what is checked).
  Each rule's texts live in the interface (`lint:rules.<id>`): a finding
  carries the rule, its range and the values the message shows.
- `Session::check_syntax(sql)` answers a `SyntaxReport`: the issues (the
  statement's position in `Driver::split_script(sql)`, the byte offset when
  the engine says where, and its message) and the positions of the
  statements the server parsed. Its default is `Unsupported`. It crosses the
  driver host as the plugin call `CheckSyntax`; a host or Bastion that
  doesn't know it answers `Unsupported`.
- Commands: `lint_script` (takes `connectionId`, `sql` and `skip_syntax`;
  returns the findings with positions in UTF-16 indices and the line),
  `lint_rules` (the list of rules for the settings) and `check_syntax`
  (Check syntax). See [`api-commands.md`](api-commands.md).

### Unknown names (all SQL and CQL engines)

The backend doesn't analyze these two rules: the editor compares the text
with the database objects the explorer knows about. Detail and cases that
aren't flagged in
[Query editor](query-editor.md#unknown-names).

| Rule | Severity | Detects |
|---|---|---|
| `unknown-table` | Warning | A table in `FROM`, `JOIN`, `UPDATE` or `INSERT INTO` that doesn't exist in the tab's database. |
| `unknown-column` | Warning | A qualified column or one from an `INSERT` list that the table doesn't have (only with the columns already loaded). |
