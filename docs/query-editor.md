# Query editor: running, navigation, parameters, snippets and result tabs

## Running part of a script

- **Run** (Cmd+Enter on macOS, Ctrl+Enter on Windows and Linux, or the
  toolbar's **Run**) runs the selection or, with nothing selected, the whole
  script.
- **Run the statement at the cursor** (Cmd+Shift+Enter or Ctrl+Shift+Enter,
  the toolbar button next to **Run**, or the editor menu) runs the statement
  the cursor is in, without selecting it. The statement is cut by the
  engine's own rules: `;`, a `GO` batch in SQL Server, a PL/SQL block ending
  in `/` in Oracle, the terminator `DELIMITER` sets in MySQL or `SET TERM`
  in Firebird, a MongoDB or Cypher statement ended by `;`… With the cursor
  between two statements (on a blank line, or after a `;`), the one before
  it runs. `DELIMITER` and `SET TERM` lines are the editor's, not the
  server's: they never run on their own. The engines that don't end
  statements at `;` are cut as they execute: see
  [Statements on other engines](#statements-on-other-engines).
- **The run lens.** With two or more statements in the editor, a dim line
  above each one offers **▶ Run**, and **Plan** (the estimated plan) on
  engines with execution plans, followed by the statement's
  [name](#named-results) when a comment gives it one. A click runs exactly
  that statement, as **Run the statement at the cursor** does. It follows
  the same rules as the **Run** button (it waits while something runs), and
  it isn't shown in a file tab without a database, nor on scripts of more
  than 500 statements or 1 MB. **Settings › General › Show "▶ Run" above
  each statement** turns it off.
- **Estimated plan** (Cmd+L or Ctrl+L) and **Run with actual plan**
  (Cmd+Shift+L or Ctrl+Shift+L) take the selection or the whole script. What
  the plan shows: [execution-plans.md](execution-plans.md).

### Production marking

A query or project-file tab on a production database shows a red line along
its top and a **PROD** chip, in the tab and at the start of the editor's
toolbar. A database is production when its connection has a production tag
(`prod`, `production`, `prd`, `produccion` or `producción`, any case) or when
a project binds it to an environment that asks before running
(`confirm_run`). The marking follows the connection's tags as you edit them,
and the tab group keeps the connection's colour. On those tabs every run that
changes data or structure asks first: see
[script-execution.md](script-execution.md#confirmations).

### Statements on other engines

The editor cuts a script into the same statements the engine's own execution
runs, so the lens, **Run the statement at the cursor** and
[named results](#named-results) agree on each one. A comment line right above
a statement names its result, and the lens sits on its first line of code.
Comments and blank lines belong to no statement.

- **Elasticsearch, OpenSearch, Open Distro and Solr (console).** A statement
  is a request: its method line (`GET`, `POST`, `PUT`, `DELETE`, `HEAD`,
  `PATCH`) and its JSON or NDJSON body, up to a blank line once the braces
  close or the next request. A line starting with `SELECT`, `SHOW`,
  `DESCRIBE` or `DESC` is an SQL statement up to its `;`, a blank line or the
  next request. Lines starting with `#` or `//` are comments.
- **Qdrant (console).** The same request form as the search consoles: a
  method line (`GET`, `POST`, `PUT`, `DELETE`, `PATCH`) with its path, and its
  JSON body up to a blank line. An SQL line is refused with a hint, since
  Qdrant has no SQL. Lines starting with `#` or `//` are comments.
- **Chroma (console).** The same request form: a method line (`GET`,
  `POST`, `PUT`, `DELETE`) with its path, and its JSON body up to a blank
  line. Paths are Chroma's own (`/api/v2/...`) or short ones relative to the
  connection's tenant and database (`/collections/<name>/get`,
  `/databases`), so a script runs on whichever database the tab is on. A
  collection is named by its name or by its id. Lines starting with `#` or
  `//` are comments. Chroma has no SQL and takes no parameters apart from
  the JSON body: each value is written as a JSON literal in the request.
- **Pinecone (console).** One request per block: a method line (`GET`,
  `POST`, `PATCH`, `DELETE`) with its path, and its JSON body. Blocks are
  separated by a blank line. `/indexes`, `/collections`, `/backups` and
  `/restore-jobs` go to the control plane. A path written
  `/indexes/<index>/<operation>` (`query`, `vectors/upsert`,
  `describe_index_stats`…) is sent to that index's own host, and a request
  without a `namespace` goes to the namespace of the tab. A document index
  (API 2026-07) takes `/indexes/<index>/documents/search` and the other
  document operations. `GET /indexes/<index>/vectors/list?fetch=true` is
  DBine's own: it lists the ids and fetches the records. Each record is a
  row. Pinecone has no SQL.
- **Milvus (console).** A request is `POST /v2/vectordb/<category>/<action>`
  (REST API v2: every request is a `POST`) with its JSON body, up to a blank
  line; for example `POST /v2/vectordb/entities/search`. The database is the
  tab's, or the body's `dbName`. Milvus queries and searches only collections
  loaded in memory. Lines starting with `#` or `//` are comments.
- **Faiss (console).** A statement is a Faiss method: the command, the index
  name and a JSON body, up to a blank line; for example
  `search docs {"vector": [0.1, 0.2, 0.3], "k": 5}`. A script runs its
  commands in order and stops at the first error. A read-only connection runs
  only the reads (`search`, `range_search`, `reconstruct`, `reconstruct_n`,
  `info`, `list`).
- **Ahnlich and Ahnlich AI (console).** The language of `ahnlich-cli`: a
  statement is a command (`LISTSTORES`, `CREATESTORE`, `SET`, `GETSIMN`,
  `GETKEY`, `GETPRED`, `DELKEY`, `DROPSTORE`, `INFOSERVER`…) that ends at a `;`
  or at the end of its line, and goes on while a parenthesis, bracket or
  brace is open. Vectors are written `[0.1, 0.2]`, values `{author: ana}`,
  and a value with commas, parentheses or spaces at its ends goes in double
  quotes. A store of another schema takes `SCHEMA <name>` at the end. Lines
  starting with `#` are comments. A failed command doesn't stop the script
  (the tab's switch changes that). In Ahnlich AI the keys are texts, or
  images as `/x` followed by their bytes in hexadecimal:
  `GETSIMN 5 WITH [a small animal] USING cosinesimilarity IN notes`.
- **Weaviate (console).** Three kinds of statement in one script. A search
  is `SEARCH` or `AGGREGATE` and Weaviate's gRPC request as JSON
  (`SearchRequest` or `AggregateRequest` in proto3 JSON, the form grpcurl
  takes: field names in camelCase or as the `.proto` writes them, enums by
  name), on the keyword's line or below it, up to a blank line once its
  braces close: `SEARCH {"collection": "Article", "limit": 5, "nearVector":
  {"vector": [0.1, 0.2]}, "metadata": {"distance": true}}`. It goes to
  Weaviate's gRPC API, the search API that replaces GraphQL, which Weaviate
  deprecated on October 26, 2026 (new Weaviate Cloud clusters come without
  it, the rest lose it on December 1, 2026 or May 1, 2027; self-hosted keeps
  it until at least May 1, 2027), so it runs on any server. A name the
  request doesn't have is an error placed in the JSON. Its objects come as
  the rows of a GraphQL `Get` (DBine always asks for the id); an `AGGREGATE`
  as one row, or one per group. A GraphQL query starts at a line that begins
  with `{` or with `query` (also `mutation`, `subscription` or `fragment`) and
  ends where its braces close; blank lines inside it belong to it. On a
  server without GraphQL it fails saying to write a `SEARCH` instead. A REST
  request is a `METHOD /v1/…` line (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`,
  `HEAD`) with its JSON body below, up to a blank line once the braces close;
  REST's search API (`POST /v1/search/<Collection>/near-vector`, `bm25`,
  `hybrid`…, a preview from Weaviate 1.39.7) answers as rows too. After a
  whole body, a `{` starts a GraphQL query. An SQL line is refused with a
  hint, since Weaviate has no SQL. Whole lines starting with `#` or `//`
  between statements are comments.
- **HelixDB (console).** Four kinds of unit in one script. **Cypher** is the
  default: a statement ends at `;` or at a blank line (HelixDB runs it at
  `POST /v2/cypher`). A unit that starts with `SELECT`, `INSERT`, `UPDATE`,
  `DELETE` or `TRUNCATE` is **SQL**, which HelixDB translates to Cypher
  (`POST /v2/sql`). A **JSON object** on its own is a native query, the
  operation tree sent to `POST /v2/query`; it ends where its braces close. A
  `METHOD /path` line with its JSON body below is a raw **HTTP request**
  (`GET /v2/diagnostics`, `POST /v2/cypher/explain`…). Vector search and index
  management (`vector_search_nodes`, `create_index`) exist only in native
  queries: Cypher and SQL have no syntax for them. Whole lines starting with
  `#`, `//` or `--` between units are comments. The language is Cypher with
  its own dialect, so `(:Label)` and `[:REL]` aren't taken for `:name`
  parameters. Errors are placed on their line. It is HelixDB 2; HelixQL (v1)
  isn't supported.
- **CouchDB.** A statement is an HTTP line (`GET`, `POST`, `PUT`, `DELETE`,
  `HEAD`, `COPY`) with its path (`POST` and `PUT` take the JSON after it as
  their body) or a Mango query. Several queries in a row are one statement
  each.
- **MongoDB, FerretDB and Amazon DocumentDB.** A statement is one shell
  unit: a `db.…` call chain (it goes on over lines that start with `.`, such
  as `.sort(…)`), a `{…}` command document, or a `use` / `show` line. The
  `;` between them is optional. Brackets, strings, regular expressions and
  comments are counted, so a multi-line aggregation pipeline is one
  statement.
- **Redis, Valkey, Dragonfly and etcd.** A statement is one command line,
  quoted as in `redis-cli` (`"…"` with backslash escapes, `'…'` verbatim) or
  `etcdctl`. A `#` at the start of an argument outside quotes starts a
  comment in Redis, Valkey and Dragonfly; `//` is not a comment. `MULTI`,
  each queued command and `EXEC` are statements of their own.
- **KDB+.** A statement is a q expression: a line that isn't indented starts
  the next one, and an indented line or an open `{…}` continues it.
- **Cassandra, ScyllaDB and Amazon Keyspaces.** A CQL statement ends at `;`.
  A cqlsh command (`CONSISTENCY`, `PAGING`, `TRACING`, `SOURCE`…) takes its
  line, with or without `;`, and `BEGIN BATCH … APPLY BATCH` is one
  statement.
- **Neo4j, Memgraph and Amazon Neptune.** A Cypher statement ends at `;`. A
  `:command` line (`:use`, `:param`, `:begin`…) is a statement of its own.
- **Azure Cosmos DB.** A statement ends at `;` outside quotes, comments and
  JSON bodies. A `-- container: x` line is a statement of its own and ends
  the one before it.
- **InfluxDB 1.** A statement ends at `;`. A `USE db` line without `;` is a
  statement of its own. InfluxDB 2 (Flux) has no statements: a Flux script
  is one query and runs whole.
- **DynamoDB.** A statement ends at `;` outside quotes, comments and `{…}` /
  `[…]` bodies.
- **Power BI (DAX).** A statement is a query, cut as Power BI runs it: `DEFINE`
  starts one and keeps every `EVALUATE` after it, and an `EVALUATE` with no
  `DEFINE` before it is a statement of its own. See [DAX](#dax-power-bi).

A line that is a statement of its own because it sets the context (`:use`,
`-- container:`, `USE`, a cqlsh command) can be run alone: it then uses the
session's current container or database. A statement that doesn't parse yet
is still one: the others keep their lens, and running it reports the error on
its line. Running the whole script runs nothing while a statement has a
syntax error, on the engines that check the script first (the consoles,
CouchDB, MongoDB, Redis, Valkey, Dragonfly and etcd).

In SQL, blank lines don't split statements: two statements with no
terminator between them are one for the engine, however far apart they are. Before
running, the text goes through [parameters](#parameters); how a script runs
statement by statement, its messages and its errors are in
[Script execution](script-execution.md). Every key above can be changed:
[Keyboard shortcuts](#keyboard-shortcuts).

## Run step by step

**Run step by step** (Cmd+Option+Enter on macOS, Ctrl+Alt+Enter on Windows
and Linux, the toolbar button after **Run the statement at the cursor**, the
editor menu, or **Editor: Run step by step** in the command palette) runs the
selection or, with nothing selected, the whole script one statement at a
time, as a debugger steps through code:

- The statement it is at is highlighted in the editor and scrolled into view.
  A bar above the editor says **Statement k of N** and its line, with
  **Run this** (runs it and stops at the next one), **Skip** (moves on
  without running it), **Run the rest** (runs to the end without stopping)
  and **Stop**. The same keys that started it run the current statement.
- The statements are the ones **Run** goes through, cut by the engine's own
  rules ([Statements on other engines](#statements-on-other-engines)): a
  T-SQL batch runs whole, `GO 5` included, a `DELIMITER` body keeps its `;`,
  and `DELIMITER` / `SET TERM` lines don't run on their own, as in a whole
  run.
- Every statement runs on the tab's session, so an open transaction, temp
  tables, session variables, a `USE` and the Auto/Manual mode carry over
  exactly as when the whole script runs. **Stop** leaves what already ran as
  it is: an open transaction stays open for **Commit** or **Rollback**.
- Each statement's results, messages and errors go to the results pane as a
  run's do, in its [named](#named-results) tab when a comment names it, so
  each one can be read before going on. Between steps the editor can still
  run anything else on the same session (Cmd+Enter on a selection, for
  example, to look at a temp table).
- A statement that fails stops there, with its error in the results pane and
  the bar offering **Retry**, **Skip** and **Stop**; **Run the rest** stops
  at it too. **Cancel** stops a statement that is running, as for any run,
  and leaves it as failed.
- The checks of a run apply to each statement: a destructive statement, or
  any change on a production database, asks before it runs (refusing leaves
  it the current one), a read-only connection refuses writes, and the
  project environment's confirmation is asked once, at the start. The
  [parameters](#parameters) are asked once for the whole script, and each
  statement runs with its values.
- Editing the text stops the stepping (the statements are no longer where
  they were; a statement already running ends first and keeps its results),
  and so does moving the tab to another connection.

The engines whose editor sends a script in one request by nature don't offer
it: [engine-support.md](engine-support.md#run-step-by-step).

## Estimated time

Next to the clock in the editor's status bar, DBine shows how long what **Run**
would run is likely to take: `≈ 2 min 10 s`. It is the selection or, with
nothing selected, the whole script. The tooltip says where the figure comes
from and how many runs it rests on. Nothing is shown when DBine has no basis
for an estimate.

### Before running

- **From DBine's own runs.** The estimate is the median of the last 20
  successful runs of the same statement on that connection and database.
  "Same statement" ignores comments and spaces.
- **Similar statements.** If DBine never ran that exact statement, it uses the
  median of the "similar" ones: the same statement with other literals or
  other values for the `:name` parameters. The estimate is then labelled
  `≈ 2 min (similar)`.
- **A script** sums the statements that have an estimate. When some have none,
  it reads `≈ 2 min o más` ("or more") and the tooltip counts them.
- A statement that failed doesn't count towards the median.
- Stored procedures and `EXEC` or `CALL` statements are statements like any
  other; with different arguments they match through the similar ones.

What is stored for this is described in [history](history.md#estimated-times).

### When the run starts

For the statements DBine never ran on that connection, it asks the engine's own
statistics when the run starts, on the Monitor's session, with a limit of
1.5 s. It never delays the run: if the engine answers later or not at all, the
statement simply has no estimate. The tooltip names the engine view the figure
comes from.

The statistics cover every database or schema of the server, because the call
has no database. The engines that give them, with versions and requirements,
are in [engine support](engine-support.md#estimated-time).

### While it runs

- The clock shows `elapsed / estimate` with a thin bar. Past the estimate it
  keeps counting and says "más de lo estimado" (more than estimated); it never
  shows a negative time left. In a script the tooltip says which statement is
  running.
- **Engine-reported progress wins** over the estimate when the engine gives
  any. Once a statement has run 3 s, DBine asks the engine every 2 s, on the
  Monitor's session, and shows its percent and time left (the tooltip adds
  the phase and the view it comes from). Only some statements report progress
  (long maintenance and loading operations, for the most part); which ones,
  per engine, is in [engine support](engine-support.md#estimated-time).
- Progress polling stops by itself after three failed polls in a row.

Server jobs and scheduled tasks show their own estimate: see
[server jobs](server-jobs.md#estimated-duration) and
[scheduled tasks](scheduled-tasks.md#estimated-duration).

### Contract

- `Session::own_process_id()`: the id of the tab's session as `processes`
  lists it, read once before a run. Default `None`.
- `Session::statement_progress(id)`: the progress the engine reports for the
  statement that session is running (`StatementProgress`: `percent`,
  `remaining_ms`, `phase`, `source`). Default `None`. Runs on the Monitor's
  session; it must be cheap and read-only.
- `Session::statement_stats(sql)`: what the engine records about past runs of
  that text (`StatementStats`: `mean_ms`, `executions`, `source`). Default
  `None`. It never runs `sql`.
- `Capabilities::statement_progress` and `Capabilities::statement_stats`
  declare them. Commands and events:
  [`api-commands.md`](api-commands.md#estimated-time-of-a-query).

## Function completion

The editor suggests the functions of the tab's engine, or what plays their
part in its language, next to the keywords, tables and columns it already
suggests. Where each engine's list comes from, and what it leaves out, is in
[Engine support](engine-support.md#function-completion).

Each suggestion shows:

- the **signature** and the **return type** (`(x, y) → integer`), when the
  source has them;
- the **description** the server gives, exactly as the server writes it
  (usually English). Engines that list no descriptions, and the lists DBine
  carries for engines that have no catalog to read, show none;
- **`+N overloads`** when a name has several signatures. They are one
  suggestion, not one per signature; the detail shows the first signature.

Picking one inserts `name()` with the cursor between the parentheses (just the
name when a `(` already follows). Functions rank above keywords, and a keyword
that has the same name as a function in the list (ignoring case) is left out,
so the function is offered once. A function in a schema or package is found by
its name (`toUp`) and shown and inserted whole (`strings.toUpper`).

The list follows the **server's version** and what is installed on it
(extensions, plugins, modules), and includes the user's own functions with
their schema. Where a server lists no functions, DBine uses a catalog built
from the engine's documentation and filtered by the server's version.

### Where it appears

In SQL-like languages (SQL, CQL, PartiQL, SQL++), Cypher and Flux:

- **Scalar, aggregate and window functions** where an expression starts: after
  `SELECT`, `WHERE`, `ON`, `BY`, `THEN`, an operator, `(` or a comma. Not in a
  column or parameter list being defined, and not inside a Cypher map or a Flux
  call, where the next word is a key.
- **Table functions** where a table goes: after `FROM`, `JOIN`, `LATERAL`,
  `APPLY`, `TABLE(` or a comma in a `FROM` list.
- **Never** in a string or a comment, where a name goes (an alias, after
  `AS`, the table after `INTO`), after a whole expression (where a clause
  keyword goes) or after a dot, unless the name before the dot is the
  functions' schema or package (`sales.`, `strings.`, `apoc.coll.`).

Functions that SQL writes without parentheses (`CURRENT_DATE`, `USER`…) are
completed as keywords, not as functions.

### By language

- **SQL dialects.** The engine's built-in functions, plus its stored and
  loadable functions, aggregates and table functions, as above.
- **Cypher and Flux.** The language's own functions: Neo4j's, with the
  installed plugins' (`apoc.coll.sum`), Memgraph's and Neptune's; Flux's
  prelude and the standard library's packages (`strings.toUpper`, shown with
  the package's import path as its schema). Neither has a grammar in the
  editor, so strings and comments are found by scanning the text with the same
  rules.
- **Redis, Valkey, Dragonfly and etcd.** Commands, offered as the **first
  word of a line**. After a command that has subcommands, its subcommands
  follow (`CLIENT ` offers `CLIENT KILL`). Picking one inserts `NAME ` with the
  blank. Inside an open `MULTI`, nothing is sent to the server to read the
  list: Redis offers the catalog DBine carries.
- **MongoDB, FerretDB, Amazon DocumentDB and CouchDB.** Operators where a key
  starts with `$`, quoted or not (`$match`, `$group`, `$gt`, `$set`; in CouchDB
  the Mango operators). A `$` in a **value** is a field path or a variable
  (`"$total"`, `"$$ROOT"`), so no operators are offered there. After a dot that
  follows a name, `)` or `]`, the shell's methods are offered
  (`db.orders.find`).
- **Solr.** Function queries inside JSON string values, because its catalog
  has no operators. Where operators exist (MongoDB, CouchDB), string values
  are data and get no suggestions.
- **Qdrant.** The keys of the query JSON (filter clauses and conditions, the
  Query API, recommendations, score formulas), offered from a static
  catalog filtered by the server's version.
- **Chroma.** The keys of the request JSON (the `where` and
  `where_document` operators, the `include` values and the collection's
  settings), offered from a static catalog: Chroma lists none of them, and
  its `/version` is the API's (1.0.0 on every 1.x server), so nothing is
  filtered by version. What only Chroma Cloud had (its `search`
  expressions, SPANN, sparse vectors, attached functions) isn't offered.
- **Pinecone.** The metadata filter operators (`$eq`, `$in`, `$exists`, `$or`…)
  and the keys of its requests' JSON (`topK`, `score_by`…), offered from a
  static catalog: Pinecone lists none.
- **LanceDB.** DataFusion's scalar, aggregate, window and table functions and LanceDB's `distance()`, `exact_distance()`, `cosine_distance()`, `inner_product()` and `fts()`, read from the console's own context.
- **HelixDB.** The functions of the Cypher profile it accepts and the keys of
  a native query, from a static catalog: HelixDB lists none and gives no
  version.
- **Faiss.** The console's commands (`search`, `range_search`, `reconstruct`, `add`, `create`, `set`, `backup`…), each with the shape of its JSON body, from a static catalog.
- **Milvus.** The functions and operators of its boolean expressions (the
  `filter` of queries and searches), `count(*)` and the keys of its search
  requests, from a static catalog filtered by the server's version (Milvus
  doesn't list them).
- **Ahnlich and Ahnlich AI.** The commands and the words they take
  (algorithms, models, `WHERE`, `SCHEMA`), from a static catalog: Ahnlich
  lists none of them.
- **Weaviate.** The editor has a GraphQL language: highlighting of
  `SEARCH` and `AGGREGATE` and their JSON, of the query (comments, strings,
  `$variables`, directives, enums) and of the REST request lines (method,
  path and the JSON body). In a `SEARCH` or `AGGREGATE`, completion follows
  the request's messages by the keys around the cursor: each message's
  fields (`nearVector`, `filters`, `sortBy`, `properties`, `metadata`…, and
  inside them theirs), the enums' values (`OPERATOR_EQUAL`…), the
  connection's collections in `"collection"` and `"targetCollection"`, and
  the collection's properties where a property goes (`nonRefProperties`, a
  filter's `target`, `path`). In GraphQL, completion follows where the
  cursor is: `Get`, `Aggregate` and `Explore` at the top; the connection's
  collections inside them (never a tenant); a collection's arguments in its
  parentheses (`where`, `limit`, `nearVector`, `hybrid`…); the keys of each
  argument; the operators after `operator:`; the properties in its braces and
  inside `path: ["…"]`, plus `_additional` and its fields (or `meta` and
  `groupedBy` in an `Aggregate`). In a REST request: the methods (and
  `SEARCH` and `AGGREGATE`) at the start of a statement, the paths after a
  method, and the collections in `"class"`.
  The arguments and fields come from a static catalog filtered by the
  server's version and its modules (`nearText` only shows with a vectorizer).
  Nothing is offered inside comments or plain strings. `.graphql` and `.gql`
  files open with this language.
- **q (kdb+).** The catalog joins q's own completion: a name that q already
  offers gains its parameters (`[x;y]`), and the others are added: q's words,
  the `.q` functions and the user's functions by namespace (`.u.upd`). The
  q-sql and control words stay keywords. Right after a query's `from`
  (`select`, `exec`, `update`, `delete`) the list opens by itself with the
  tables.

- **SQL lines of the Elasticsearch, OpenSearch, Open Distro and Solr
  consoles.** A line starting with `SELECT`, `SHOW`, `DESCRIBE` or `DESC`
  starts an SQL statement, which ends where the console ends it (a blank line,
  a `;` or the next request line). Inside it, the engine's SQL functions are
  offered by the SQL rules above, with strings and comments found by scanning
  the text, and the JSON suggestions (operators, function queries) are not.
  Those SQL functions never appear in the JSON lines. In a string, a backslash
  escapes a quote only when a letter or digit follows that quote (`'it\'s'`
  reads as one string); an escaped quote followed by anything else, as in
  `'say \'hi\' now'`, is misread, and nothing is offered after it in that
  statement. On Solr the SQL functions exist only on SolrCloud, and only when
  its `/sql` handler loads.
- **DataFrame SQL notebook cells.** They have no connection, so their
  functions are DuckDB's, read from the DuckDB DBine keeps on the computer.
  That DuckDB is downloaded the first time a DataFrame SQL cell runs; asking
  for the functions never downloads it. Until then these cells offer no
  functions, and after that run they offer DuckDB's built-ins. The list is
  read once per app run. See [Notebooks](notebooks.md).

Engines with no catalog (and Elasticsearch's, OpenSearch's and Open Distro's
JSON lines, which call no functions) get nothing extra; their completion is
unchanged.

### When the list is read

The catalog is read **once per connection and database**, the first time the
editor needs it, and kept while the app runs. It is dropped when the
connection disconnects, reconnects, is edited or is deleted, and the next
request reads it again, so functions created or dropped meanwhile show up. Each
database has its own list: the editor reads the one of the database it is on. Reading is one request to the
server (never one per function), and if it fails the editor falls back to the
documentation catalog instead of showing an error. Connections through the
Enterprise gateway get no functions yet
([Engine support](engine-support.md#function-completion)).

### Contract

A driver offers the list through `Session::function_catalog`, which by default
returns `Error::Unsupported` (the editor then offers nothing extra; the Tauri
command `function_catalog` turns it into an empty list). Each entry is a
`FunctionInfo` with `name`, `kind`, `args`, `returns`, `description` and
`schema`. `kind` is one of `Scalar`, `Aggregate`, `Window`, `Table`,
`Operator` (MongoDB and CouchDB operators), `Command` (Redis and etcd) or
`Procedure` (stored procedures, offered only after `EXEC` and `CALL`: see
[Smarter SQL completion](#procedures-after-exec-and-call); on the wire a
procedure is `command` plus `procedure: true`, which older apps can read). A
read-only session forwards the call. Documentation catalogs are text files with
one entry per line, `<kind> name(args) [-> returns] [since=x.y] [until=x.y]`,
read with `functions::parse_catalog(text, version)`.

## Smarter SQL completion

On top of names and functions, the SQL and CQL editors write the parts of a
statement that follow from the database's structure: the columns behind a
`*`, a join's condition, a table's alias, an `INSERT` or `UPDATE` column list,
and a call's parameters. It runs in query tabs and in a notebook's SQL cells
on a connection. DataFrame SQL cells get `*` expansion, aliases and signature
help from DuckDB's catalog, but no JOIN conditions, column lists or routine
parameters, since their tables have no keys or routines. The non-SQL
consoles (MongoDB, Redis, the vector engines'), DAX, q and GraphQL keep their
own completion. What each engine gives (foreign keys, routine parameters) is
in [Engine support](engine-support.md#smarter-sql-completion).

Everything is computed in the editor from what it already has or reads once:
nothing goes to the server on each keystroke.

### Expand `*`

**Tab** with the caret on a `*` or `t.*` of a select list (just before or just
after it) replaces it with the columns of the tables it stands for, joined with
`, `. The same expansion is the item **Expand columns** when completion is
asked for with ⌃Space on the star, and the quick fix of the `SELECT *`
code-quality warning (hover the warning).

- Only a star that is a select-list item: after `SELECT`, `DISTINCT`, `ALL`,
  `TOP n` or a comma of the select list, and followed by a comma, `FROM`, a
  blank or the end. `count(*)`, `a * b` and `SELECT 2 * 3` are never touched;
  elsewhere Tab keeps indenting.
- Only the statement under the caret, and its innermost query.
- With one table, the bare column names; with several, each column is
  qualified by its table's alias, or by the table's name when it has none
  (`c.id, c.name, o.id, o.total`), in the order of `FROM`. `t.*` gives only
  that table's columns.
- A derived table or CTE with a column that has no name (`total * 2`)
  keeps its own star (`d.*, c.id, c.name`), so nothing is lost; alone, or
  as `d.*`, it isn't expanded.
- Names are written as the engine reads them (here and in every name the
  editor writes: JOIN conditions, aliases, column lists, related tables).
  A name stays bare only when it is letters, digits and `_`, isn't a
  reserved word (`user`, `order`, `key`…) and, on engines that fold bare
  names, is already in their case: lower case on PostgreSQL, CQL, Informix
  and GBase 8s, upper case on Oracle, Db2, Snowflake, Firebird, SAP HANA and
  Phoenix (`"Id"` on PostgreSQL and on Firebird, `"id"` on Oracle). Otherwise it goes in the engine's quotes (`"x"`, `[x]`,
  `` `x` ``) with the quote inside doubled, or backslash-escaped on
  BigQuery, Spanner and ClickHouse.
- When a table's columns aren't loaded yet, the editor loads them as the
  explorer does, and the Tab expands once they arrive if the caret didn't move.

Read-only editors don't expand.

### JOIN conditions from foreign keys

After `JOIN table [alias] ON ` the list opens by itself with the **whole
condition** of each foreign key between the new table and the tables already
in the query, first in the list: `c.id = o.customer_id`. In each condition
the new table's column is on the left.

- A key with several columns gives one condition, its pairs joined with
  `AND` in the key's order.
- A table joined to itself (`employees e JOIN employees e2 ON`) gets both
  directions.
- A key declared without the referenced columns (SQLite's bare
  `REFERENCES parent`) pairs with the parent's primary key.
- Each item's detail names the table the key points to ("Foreign key to
  customers").

After `JOIN `, the tables related by a foreign key to one already in the
query come **first**, once each, with the detail "Related by foreign key to
orders"; the other tables follow as usual. A related table goes with its
schema when the query writes the table it relates to with one
(`FROM sales.customers c JOIN ` → `sales.orders o`), or when it lives in
another schema than that table.

The keys are the ones the ER diagram and the [jump by foreign key](engine-support.md#jump-by-foreign-key)
use (`Session::database_schema`). They are read **once per database**, the
first time a JOIN or a column list needs them, and shared with the jump's
five-minute cache; a failed read is asked again after 30 seconds. They are
never read on engines that report no foreign keys nor on those whose metadata
reads are billed (BigQuery).

### Automatic aliases

A table completed after `FROM`, `JOIN` or a comma of a `FROM` list is inserted
with an alias: the initials of its words, in lower case (`order_items` →
`oi`, `OrderItems` → `oi`, `customers` → `c`). A name that doesn't start with
a letter gets a `t` in front (`2024_sales` → `t2s`). An alias already used in
the statement, a short SQL word (`as`, `in`, `is`, `on`, `or`, `to`, `by`,
`set`, `top`…) or a word any dialect reserves (`add`, `user`, `level`…) gets
`2`, `3`… after it (`c2`, `is2`, `add2`).

The alias is added only when nothing names the table already: the rest of the
line has to be empty or start with `,`, `)`, `;` or a clause word (`WHERE`,
`JOIN`, `ON`, `GROUP`, `ORDER`, `LIMIT`, `UNION`, `HAVING`…). Never after
`INTO`, `UPDATE`, `DELETE [TOP (n)] FROM` or `TABLE`, and never in CQL, which has no
table aliases.

Settings › General › **Add aliases automatically** turns it off (on by
default).

### Column lists

- `INSERT INTO table ` offers `(a, b, c) VALUES (…)`: the column list and a
  field per value, named after its column, to move through with Tab.
- `UPDATE table [alias] SET ` offers `a = …, b = …`, an empty field per value.

The list opens by itself after the blank and the item is first. Identity and
auto-increment columns (those the engine reports as auto-increment, and
`GENERATED … AS IDENTITY`) and computed ones (`GENERATED ALWAYS AS (…)`,
SQL Server's `AS (…) [PERSISTED]`, `rowversion`, and `timestamp` on SQL Server
and SAP ASE, where the server writes it; on SAP SQL Anywhere `timestamp` is a
date and stays) are left out. The flags come from the
database's structure where it was read for foreign keys, else from the
columns the explorer loaded for that table (loaded on demand, as for `*`).
Read-only editors don't offer it.

### Signature help

Inside a call's parentheses a tooltip above the line shows the function's
signature with the **current parameter in bold**:
`total_cliente(p_cliente bigint, p_desde date) → numeric`. Optional
parameters are in brackets, `OUT`, `INOUT` and `VARIADIC` ones carry their
mode, and `+N overloads` says the name has other signatures (the one shown is
the first that has enough parameters for the argument under the caret).

- The argument under the caret is counted at the call's own commas: nested
  calls, strings and comments don't count.
- `EXEC p @b = 1, @a = ` (T-SQL named arguments, in any order) highlights the
  parameter named.
- Not in lists that aren't calls: `INSERT INTO t (…)`, `IN (…)`, `VALUES (…)`,
  a `CREATE FUNCTION`'s parameter list.
- The parameters come from the engine for the user's own functions and
  procedures (`Session::routine_parameters`, below). For the rest the
  catalog's signature is read as parameters when it is written as
  `name type, …`; otherwise the tooltip shows it whole, with nothing in bold.
- It follows the caret and the text, on documents of up to 500,000 characters.

### Procedures after `EXEC` and `CALL`

After `EXEC`, `EXECUTE`, `EXECUTE PROCEDURE` or `CALL` the editor offers the
database's procedures (`Procedure` entries of the function catalog), with
their schema, where that keyword runs one. Picking one inserts it with its
parameters as fields to fill:

- after `CALL`, on every engine: `close_month(p_month)`, each name a field;
- after `EXECUTE PROCEDURE` (Firebird, Informix): the same;
- after `EXEC` or `EXECUTE` on SQL Server, Azure SQL, Synapse, Fabric,
  Babelfish, SAP ASE, SAP SQL Anywhere and engines on the generic dialect
  (SQL Server behind the generic ODBC preset): T-SQL's named arguments,
  `dbo.close_month @month = …, @total = … OUTPUT` (`OUTPUT` on the out and
  in/out parameters);
- after `EXEC` or `EXECUTE` on Oracle: SQL*Plus's `EXEC close_month(p_month)`.

Elsewhere `EXECUTE` runs a prepared statement (PostgreSQL, MySQL, Db2) or
dynamic SQL (Snowflake), and PostgreSQL's `EXECUTE PROCEDURE` names a
trigger's function: no procedure is offered there.

Without known parameters it inserts the name and a blank (T-SQL form) or
`name()` with the caret inside.

### When routine parameters are read

A routine's parameters are read **once per routine, connection and database**, the first
time a call to it, or its procedure item, needs them, and kept while the app
runs. A routine is its catalog entry's schema and name as spelled (on
PostgreSQL `"Total"` and `total` are two) and whether it is a procedure (a
MySQL function and procedure may share a name). Only the user's routines (a
function with a schema, or a procedure) are asked for; built-ins use the
catalog. The read runs on the connection's
metadata session with a 10-second limit. A failure (a timeout, an error)
shows no error: the editor keeps the catalog's signature and asks again only
after 30 seconds. An answer is kept even when it is empty; a driver host older
than the call answers like an engine without routine parameters, with an
empty list.

### Contract

`Session::routine_parameters(&ObjectRef)` returns one `RoutineSignature` per
overload: `params` (`name`, `data_type`, `mode` `In`, `Out`, `InOut` or
`Variadic`, `has_default`) and `returns` (empty for a procedure). The routine
is named as its `function_catalog` entry is: `schema` is the entry's schema,
`name` its name. An unknown routine answers an empty list, and an engine
without them `Error::Unsupported`, which the Tauri command
`routine_parameters` turns into an empty list. A read-only session forwards
it, and the plugin protocol carries it as `Call::RoutineParameters`.

## Names in document, graph, command and HTTP consoles

Outside SQL, completion offers the database's own names where a request
names one:

| Engine | Where | Names |
|---|---|---|
| MongoDB | after `db.` | collections; a name that isn't a plain identifier goes in as `db.getCollection("name")` |
| Elasticsearch, OpenSearch | the path right after the method (`GET /`, and after a comma in `GET /a,`) | indices, aliases and data streams |
| Solr | after `/solr/`, `/api/collections/` or `/api/cores/` | collections |
| Qdrant, Chroma | after `/collections/` | collections (and Qdrant's aliases) |
| Pinecone | after `/indexes/` | indexes |
| Milvus | in the body's `"collectionName": "` | collections and aliases |
| CouchDB | the path right after the method | the connection's databases |

In the command consoles, completion offers names where the command takes
one. Which argument takes a name comes from the engine's command catalog
(the server's own, for Redis and Valkey), so module commands are covered
too:

| Engine | Where | Names |
|---|---|---|
| Redis, Valkey, Dragonfly | an argument the command's syntax calls `key`, `source` or `destination` (`GET `, `DEL a `, `LMOVE `, `XREAD … STREAMS `) | keys |
| Redis, Valkey, Dragonfly | an argument called `index` (`FT.SEARCH `, `FT.INFO `) | search indexes |
| etcd | the key of `get`, `put`, `del` (`--flags` don't count) | keys |
| Ahnlich, Ahnlich AI | the store of `GETSTORE `, `LISTSTOREENTRIES `… and after `IN ` | stores |
| Faiss | the index after `search`, `info`, `add` and the other commands that take an existing one (not `create`) | indices |

A key with spaces or quotes goes in quoted (`"my key"`). The explorer loads
only part of a big keyspace: reaching the slot asks the server for the keys
that start with what you typed.

In Flux (InfluxDB 2), completion offers names inside the strings that take
one: the buckets in `from(bucket: "`, the measurements of the bucket the
query reads where `_measurement` is compared (`r._measurement == "`,
`r["_measurement"] != "`), and where `_field` is, the field keys of the
measurement the query compares `_measurement` to (not its tags). The bucket is
the one in the query's last `from(bucket: …)` before the cursor, or the tab's
bucket when the query has none. A quote in a name is escaped. Measurements not
loaded yet are asked of the server: the tab's bucket's by what you typed,
another bucket's all at once the first time it's named, and a measurement's
fields when it's reached.

In Cypher (Neo4j, HelixDB), completion offers the graph's names where a
query takes one:

| Where | Names |
|---|---|
| after a node pattern's colon (`(n:`, `(:`, `:A:`, `:A\|`, `:A&!`) and a label predicate (`WHERE n:`) | labels |
| after a relationship pattern's colon (`-[r:`, `<-[:A\|`) | relationship types |
| after `n.`, where the query binds `n` to a label or type (`(n:Person)`, `[r:ACTED_IN]`) | that label's or type's properties |
| a key in a pattern's map (`(n:Person {`, `{name: 'x', `) | the label's properties |

A name that isn't a plain identifier goes in backticks (`` `Big Thing` ``).
No names are offered in a map's value, a string or a comment, or after the
dot of a variable bound to no label (functions such as `apoc.` go there).
A label whose properties aren't loaded yet asks the server for them.

The list filters as you type. A path segment that starts with `_` is the
engine's API (`/_cat`, `/_all_dbs`), so no names are offered there. A name
that isn't a plain path segment goes in URL-encoded (`my%20docs`), and in
Milvus's JSON with its quotes escaped. The explorer may know only part of a
big database: reaching the slot asks the server for the names that start
with what you typed, and the list opens again when they arrive if the
cursor stayed.

## Compare a query with another

**Comparar con…** in the editor's menu (right-click) takes the selection, or
else the statement at the cursor, and opens a [data compare of two
queries](data-compare.md#comparing-two-queries) with that query on the left
and the right side empty. The statement's `:name` parameters are asked for
first, as running it does; cancelling that dialog cancels the compare. The
same item is in a result tab's menu ([Result tabs](#result-tabs)).

## Go to definition from code

- **⌘+click** (Ctrl+click on Windows and Linux) on the name of a table, view,
  collection or routine opens it. While the key is held, the names DBine
  recognizes are underlined on hover.
- Tables and collections open their **structure**; views and routines, their
  **definition**. What has no columns or code (a Redis key, for example) opens
  its data.
- The editor menu (right-click) adds **Go to definition** and **Show in
  explorer**, which expands the tree down to the object and selects it.

Names are looked up among the objects of the tab's database that the explorer
knows (its cache first, and what the server answers afterwards). It
recognizes schema-qualified names (`sales.orders`), names in quotes or
brackets (`"Orders"`, `[Orders]`, `` `orders` ``) and `FROM`/`JOIN` aliases: a
click on `p` or on `p.total` opens `p`'s table. The exact spelling is looked
up first and, if it isn't there, case-insensitively. In MongoDB it recognizes
the collection in `db.orders.find(…)`; in HTTP consoles, the index in the
path; in Cypher, the label.

## Unknown names

With [Code quality](code-quality.md) on, the editor flags as a **warning**
(never as an error, and it never prevents running):

- `unknown-table`: a table in `FROM`, `JOIN`, `UPDATE` or `INSERT INTO` that
  doesn't exist in the tab's database.
- `unknown-column`: a qualified column (`alias.column`, `table.column`) or
  one in an `INSERT`'s column list that the table doesn't have. Only when the
  table exists and its columns are already loaded.

It flags nothing while the database's objects haven't loaded, nor what can't
be known from the text: temporary tables (`#tmp`), table variables (`@t`),
CTEs, aliases, what the same script creates (`CREATE TABLE`,
`SELECT … INTO`), table functions (`generate_series(…)`), engine catalogs
(`pg_*`, `sys.*`, `information_schema`, `dual`…), names of another schema the
database doesn't have (another database, a linked server) and dynamic SQL,
which is inside strings.

Both rules are turned off in **Settings › Code quality**, like the others.

## DAX (Power BI)

A Power BI connection (semantic models) uses the DAX editor, also for `.dax`
files before they have a connection.

- **Highlighting.** Comments (`//`, `--` and `/* */`), strings (`"…"`, with
  `""` for a quote), table names (`'Sales'`), column and measure references
  (`[Amount]`), keywords, numbers, `TRUE` and `FALSE`, the operators, and
  functions, dotted names included (`INFO.VIEW.TABLES`, `STDEV.S`).
- **Statements.** A script is cut into units as the service runs them:
  `DEFINE` starts a unit and keeps the `EVALUATE`s after it, and an
  `EVALUATE` without a `DEFINE` before it is a unit of its own. The run
  lens, **Run the statement at the cursor** and the [named
  results](#named-results) work on those units. The comment line above a
  unit (`//` or `--`) names its result. A `DEFINE` followed by several
  `EVALUATE`s answers one result per `EVALUATE`: the comment line right
  above an `EVALUATE` names its result, which gets a tab of its own, and
  the others stay with the unit (in its tab, or in the run's when the unit
  has no name). A named `EVALUATE`'s tab holds the whole unit, its
  `DEFINE` with it: **Run again** runs the unit and sends each result to
  its tab again, and **Export** and the chart over the whole result run
  only that `EVALUATE`, with the unit's `DEFINE`.
- **Completion.** The tables, columns and measures come from the explorer,
  and the functions from the model's catalog
  ([function completion](#function-completion)). Right after `EVALUATE `
  the list opens by itself with the tables; elsewhere an empty word waits
  for ⌃Space.
  - After `'`: the model's tables and the `DEFINE TABLE` names of the unit;
    picking one closes the quote.
  - After `'Table'[` or `Table[`: that table's columns, then its measures.
  - After a bare `[`: the measures, the unit's own `DEFINE MEASURE` and
    `COLUMN` names, and the columns of the tables the unit names.
  - On a plain word: tables (quoted where DAX needs it), the unit's `VAR`
    names, measures (inserted with their brackets), the model's
    user-defined functions, the keywords and the DAX functions, inserted as
    `NAME()`. Table functions are offered wherever an expression starts,
    and dotted names whole.
  - After `DEFINE MEASURE` or `DEFINE COLUMN` only the tables are offered,
    because the table comes first (`MEASURE 'Sales'[Margin] = …`).
  - Nothing is offered where you give a new name (after `VAR`, `DEFINE
    TABLE` or `DEFINE FUNCTION`, or in a user-defined function's parameter
    list), nor inside strings and comments.
  - Picking a name inside quotes or brackets also replaces the rest of that
    name up to its closing quote or bracket, but not when what follows is
    other code. Snippets and notebook `{{parameters}}` are never offered
    inside a `'table name'` or a `[column or measure]`.
- **Units in the results.** Each `EVALUATE` returns a table; a value goes
  in braces (`EVALUATE { [Total Sales] }`). Every result is a normal result
  tab: export, chart and the other result features work on it.
- **Navigation.** ⌘/Ctrl+click on a table opens its structure, on a
  `[Measure]` its definition (the measure of the table written before it
  first), and on `'T'[col]` the structure of `T`.
- **Hover.** Resting the pointer on a table's name shows its columns. On a
  `[column]` or a `[measure]`, alone or after its table, it shows what it
  is, with its full `'Table'[name]`:
  - a column: its type, whether it's a key, and its description;
  - a model measure: its description, expression, type and format string
    (without write permission on the model the expression is hidden, and
    the popup says so);
  - a measure or column of the query's own `DEFINE`: its expression, which
    hides the model's one of the same name;
  - a column the query makes itself (named by a string, as in
    `ADDCOLUMNS(…, "Margin", …)`): that it comes from the query.

  A name written after its table is that table's measure, then its column,
  then another table's measure. A name alone is the query's or the model's
  measure, a column the query makes, then a column of the table that gives
  it its row context (the table of the `FILTER`, `ADDCOLUMNS`, `SUMX` or
  other iterator around it, the closest first), then of the tables its own
  `EVALUATE` or `DEFINE` definition names, then of the rest of the unit's,
  in their order: in a star schema, keys and dates often share names
  across tables. A name nothing knows says so when a model table is
  written before it or named in the unit; otherwise there is no popup.
- **Snippets** (type the abbreviation and press **Tab**):

  | Abbreviation | Inserts |
  |---|---|
  | `ev` | `EVALUATE TOPN(n, 'Table')` |
  | `def` | `DEFINE MEASURE … EVALUATE { [Measure] }` |
  | `sc` | `EVALUATE SUMMARIZECOLUMNS(…)` with a column and a measure |
  | `topn` | `TOPN(n, …, [Measure], DESC)` |
  | `calc` | `CALCULATE([Measure], filter)` |
  | `var` | `VAR … RETURN …` |
  | `info` | `EVALUATE INFO.VIEW.TABLES()` |
  | `cmp` | a measure next to the `SUM` of a column, by year |

- **Files.** Scripts are saved and opened as `.dax` files, in the library,
  projects and Git.
- **What DAX doesn't have here.** No `:name` query parameters (the service
  takes only the DAX text, which has no marker for one; a notebook's
  `{{name}}` parameters do work, written as DAX literals) and no
  **Format** (no DAX formatter runs inside the app, and the online ones
  would receive your code).
- **Code quality.** The editor marks the DAX best practices (`FILTER`
  over a whole table in `CALCULATE`, `IFERROR`, `/` instead of `DIVIDE`,
  `SUMMARIZE` with calculated columns, `TOPN` without `ORDER BY`…; see
  [`code-quality.md`](code-quality.md#power-bi-dax)), and **Optimize**
  offers the DAX rewrites
  ([`query-optimizer.md`](query-optimizer.md#dax-power-bi)).

## Parameters

If the text being run has parameters, before running it **Query parameters**
opens with one per row: the type (**Text**, **Number**, **Date** or
**NULL**) and the value. On the right you see the literal that will end up
in the text, with the engine's quoting (`'O''Brien'`, `N'…'` in SQL Server,
`DATE '2024-05-01'`, `ISODate("…")` in MongoDB…). **Cancel** runs nothing.
Values are remembered per tab.

What is recognized as a parameter:

- `:name`, outside strings and comments. Never a `::type` cast, an array
  slice `a[1:n]`, the `:=` assignment, nor anything attached to another word
  (`a:b`).
- `?` in engines that use it as a placeholder and not as an operator: MySQL,
  MariaDB, SQLite, Db2, Trino, Snowflake, Hive, Spark, Databricks, DynamoDB
  (PartiQL), Couchbase, Cassandra and generic ODBC. Not in PostgreSQL (`?` is
  a jsonb operator) nor in ClickHouse (ternary operator). Each `?` is a
  separate parameter; a repeated `?1` is a single one.
- `@name` only in BigQuery, Spanner and Cosmos DB, where it is a parameter.
  In SQL Server, Sybase and MySQL `@` is a variable and isn't asked for.

A script that defines code (`CREATE PROCEDURE`, `CREATE TRIGGER`,
`EXECUTE BLOCK`…) doesn't ask for parameters: its `:name`s are variables of
the code itself (for example `:new.column` in an Oracle trigger).

Everything that executes goes through the same dialog: **Run**, the
statement at the cursor, plans and **Run on several databases**.

With **Don't ask again in this tab: use these values** checked, the tab's
next runs fill in the remembered values without opening the dialog. It still
opens for a parameter that has no value yet. **Edit parameters…** in the
editor menu opens the dialog without running, to change the values or to
uncheck that option.

**Not parameters: run the text as is** is for text where `:name` is the
engine's own syntax. It runs the text unchanged and stops looking for
parameters in that tab; **Ask for parameters when running** in the editor
menu turns it back on.

## Formatting

**Format** (⇧⌥F, or right-click › **Format**) formats the selection, or the
whole text when nothing is selected, as one change that ⌘Z undoes.

### Profiles

**Settings › Format** holds named formatter profiles for SQL and CQL (on
every SQL engine and on Cassandra). Each profile sets:

| Option | What it does |
|---|---|
| Keywords, Data types, Functions, Table and column names | Their case: as written, UPPERCASE or lowercase |
| Indentation style | Standard, or in columns aligned left or right (the column layouts indent by 10 characters, so the next two options don't apply to them) |
| Indent spaces | 1 to 8 spaces per level |
| Indent with tabs | Tabs instead of spaces |
| AND and OR | At the start or at the end of the line |
| Maximum width of an expression in parentheses | 20 to 200 characters: a shorter one stays on one line |
| Blank lines between statements | 0 to 5 |
| Operators without spaces | `a=b` instead of `a = b` |
| Semicolon on its own line | The `;` goes on the line after the statement |

- The built-in **Default** profile formats as DBine always did and can't be
  edited. **New profile** copies the profile shown, with a free name.
- **Use as default** makes the profile shown the one **Format** uses. A
  live preview shows a sample query formatted with it as you change it.
- **Export…** saves your profiles as a JSON file and **Import…** reads one,
  to share a team's style. An imported profile whose name you already have
  (ignoring case) replaces yours and keeps its place, so the connections
  that use it still do; the rest are added. One without a name gets the
  default name, and one whose name came earlier in the file a free one
  (`Team (2)`).
- A blank or repeated name is shown as an error and saved as the default
  name or a free one, so no profile is ever lost.
- Profiles are stored in the settings (`editor.format.*`), which travel with
  sync.
- `{{parameters}}` of library scripts stay whole with any profile, on every
  dialect.

### A profile per connection

A connection can format with its own profile, to follow the style of the
team that owns that database:

- In the connection's form, **Format** offers the profile in use, the
  built-in **Default** or any of your profiles. It shows on every engine the
  profiles apply to (SQL and CQL).
- On DBine Enterprise connections, whose form belongs to the company, choose
  it with right-click › **Format profile**. The choice is yours, on this
  computer and the ones you sync with.
- Every query tab on the connection formats with it. If its profile is
  deleted, the connection goes back to the profile in use.

### Format on paste

Off by default. Turn on **Format on paste** in **Settings › Format** and SQL
you paste into a query tab is formatted as it lands:

- Only SQL statements: text that starts, after any comments, with a
  statement of the engine (`SELECT`, `WITH`, `INSERT`, `UPDATE`, `DELETE`,
  `MERGE`, `CREATE`, `ALTER`, `DROP`, `CALL`, `EXEC`, `DECLARE`, `BEGIN`,
  `GRANT`, `VALUES`…). A column of IDs, rows copied from a grid or an error
  message are pasted as copied.
- Only text of more than one line, up to 100,000 characters; a single line
  is pasted as copied.
- Never inside a string or a comment, nor with several cursors: there it is
  a plain paste.
- With the profile of the tab's connection (see above).
- The paste and its formatting are one step: one ⌘Z takes the whole paste
  back. Text the formatter can't read is pasted as copied.
- **Paste without formatting** (⇧⌘V, Ctrl+Shift+V on Windows and Linux, or
  right-click) pastes the clipboard as copied.

### Code left as written

Code between these two comments is left exactly as written:

```sql
/* sql-formatter-disable */
SELECT id,   name
  FROM   t;      -- aligned by hand
/* sql-formatter-enable */
```

- Only block comments (`/* … */`) work, with or without spaces inside them;
  a `--` line comment doesn't.
- A `disable` without its `enable` runs to the end of the text.
- In SQL Server and Sybase scripts, a `GO` line inside the region stays in
  it as written; it doesn't split the script into batches there.
- To add the comments: type `nofmt` and press **Tab**. With a selection,
  press ⌃Space and pick `nofmt`, or right-click › **Exclude from
  formatting**: the selection is wrapped in them, unchanged.

## Syntax check

On the SQL engines with a parser grammar, the editor underlines a statement
its engine's parser can't read while you type, only where it's sure it reads
the statement as the engine does. **Check syntax** (⌘⇧K, the toolbar button,
right-click › **Check syntax** or the command palette) asks the server to
parse the selection, or the whole text, without running any of it; its marks
go away on the next edit. In other editors (notebook cells, consoles that
aren't SQL), ⌘⇧K keeps deleting the line. What each one checks, and on which
engines:
[Code quality › Syntax errors](code-quality.md#syntax-errors).

## Snippets

Type an abbreviation and press **Tab**: it expands and the cursor lands in
the first field; **Tab** and **Shift+Tab** move between fields. Abbreviations
also show up in autocomplete.

Each engine has its built-in set in its syntax:

| Abbreviation | Inserts |
|---|---|
| `sel`, `selw` | `SELECT *` with the engine's limit (`TOP`, `LIMIT` or `FETCH FIRST`), with or without `WHERE` |
| `selc`, `seld`, `grp` | `COUNT(*)`, `DISTINCT`, grouped count |
| `ins`, `upd`, `del` | `INSERT`, `UPDATE … WHERE`, `DELETE … WHERE` |
| `cte`, `ij`, `lj`, `exi` | `WITH`, `INNER JOIN`, `LEFT JOIN`, `WHERE EXISTS` |
| `crt` | `CREATE TABLE` with the engine's identity column |
| `tran`, `try`, `proc`, `func`, `ups`, `blk` | Depending on the engine: transaction, `TRY/CATCH`, procedure, plpgsql function, upsert, PL/SQL block |
| `nofmt` | A region **Format** leaves as written (every SQL engine and Cassandra); with a selection, it wraps it (see [Formatting](#formatting)) |

MongoDB (`find`, `agg`, `ins`, `upd`, `del`, `idx`…), Redis, etcd, Cypher,
Flux, Elasticsearch/OpenSearch/Solr, CouchDB, Cassandra and KDB+'s q
(`sel`, `agg`, `aj`, `upd`, `ins`, `ups`, `del`…) have their own.

In **Settings › Snippets** you add your own: abbreviation, engines (one, all
SQL or all) and the text, with fields `${1:text}` (the number sets the order,
the text is the initial value) and `${}` where the cursor ends. A custom one
with the same abbreviation replaces the built-in one. They are stored in the
settings (`editor.snippets`), which travel with sync.

## Result tabs

Each run's results stay in the editor until a later run replaces them or you
close them, so you can go back to an earlier result without running it again.

- **How many are kept.** By default each editor keeps one unpinned result: a
  new run replaces it. **Settings › General › Results each editor keeps**
  raises that, up to 20. Past it, the unpinned result that ran longest ago
  closes when a run ends. [Named results](#named-results) don't count, as
  pinned ones don't.
- **Pin.** The pin on the results bar, or on a result's tab, keeps that
  result: later runs open a tab next to it instead of replacing it. A pinned
  result doesn't count toward the limit and only closes when you close it.
- **The tabs.** With more than one result, or a pinned or named one, the
  tabs show above the results, each with its name or the first line of its
  query, and the time it ran. Hovering one shows its name, its query, the
  connection and database it ran on, and the date. A spinner marks the run
  in progress and a red mark one that ended with an error.
- **A tab's menu** (right-click, or Shift+F10): **Pin** or **Unpin**, **Run
  again**, **Rename**, **Copy query**, **Comparar con…**, **Close**, **Close
  other unpinned** and **Close unpinned**. **Comparar con…** opens a
  [data compare of two queries](data-compare.md#comparing-two-queries) with
  that result's query on the left; it is off for the result of a run on
  several databases. A middle click closes a tab; the one running can't
  be closed.
- **Run again** runs the same text, with the parameter values it had, and
  its results replace that tab's. It's offered while the editor is on the
  connection and database where the result ran. A result of **Run on several
  databases** runs again from that dialog.

Each tab keeps its own sub-tab, sort, view (table, JSON, chart, pivot table,
map) and pending edits. An export or a whole-result chart of a tab runs that tab's
query again, on the connection and database where it ran, not the editor's
current text.

**Kept when DBine closes.** With **Settings › General › Keep results when
closing DBine** on (the default), each editor's result tabs are also saved
to an encrypted file on this computer. Close DBine, or it crashes, and each
editor shows its tabs again when it opens: pinned and named ones, the order
and the rows as they were, without running anything or connecting. Closing an
editor deletes its saved results, and with none left the file goes too.
**Space for saved results** (2 GB by default) caps them, dropping the
oldest unpinned ones first, and **Clear now** deletes them all. Without a system keychain they stay in memory only.
Details: [results-store.md](results-store.md).

## Named results

A line comment right above a statement names its result:

```sql
-- Active customers
SELECT id, name FROM customers WHERE active;

-- Orders this month
SELECT id, customer_id, total FROM orders
WHERE created >= date_trunc('month', now());
```

- **The name** is the comment on the line just before the statement, with
  no blank line between, without its marker and spaces. The markers are
  the engine's line comments: `--` in SQL; `#` where the engine has it
  (MySQL and family, ClickHouse, BigQuery, Spanner, Redis and the JSON
  consoles); `//` where it has it (Snowflake, Dremio, Drill, Cassandra,
  MongoDB, Neo4j, Flux and the JSON consoles); `/` in KDB+'s q. With
  several comment lines, the closest one wins. Where the engine keeps the
  comment as part of the statement (MongoDB's and Neo4j's `//`, Redis's
  `#`), the comment lines the statement starts with name it the same way,
  and its lens goes over its first line of code. Block comments
  (`/* … */`), a comment after code on the same line and Db2's
  `--#SET TERMINATOR` lines don't name. A long name is kept whole: the tab
  shows it shortened, and hovering the tab shows all of it.
- **Its own tab.** A named statement's result goes to a result tab with its
  name, whatever ran it: the whole script, a selection, **Run the statement
  at the cursor** or its lens. Running a statement with that name again
  refreshes that tab in place instead of opening another one, and the tab
  keeps its place. Named tabs don't count toward **Results each editor
  keeps**: like pinned ones, they close only when you close them. A name is
  a statement's: a SQL Server or Sybase batch that holds several statements
  (a script without `GO` is one) takes none, and its results stay in the
  run's tab; **Run the statement at the cursor** or the lens runs one of
  them, which takes its name.
- **A script with named statements** runs as always, its progress live in
  the run's own tab. When it ends, each named statement's results, messages
  and errors move to its tab. What's left (statements without a name,
  messages of no statement) stays in the run's tab, which then shows its
  first statement without a name; if nothing is left, that tab closes and
  the run's first named tab shows. **Run again** on the run's tab runs the
  script again and splits it the same way. When two statements of a run
  have the same name, the first one gets the tab.
- **Run again** and **Export** on a named tab run only its statement, and
  the line of each message still takes you to the statement in the editor.
  On the run's own tab, which keeps only some of the script's results,
  **Export**, editing the grid, the jumps by foreign key and the chart over
  the whole result each read the statement its result came from, not the
  whole script.
- **Engines that get the whole text in one request.** Where the engine
  numbers the statements itself (MongoDB, Redis, Neo4j, Firebird and
  others), a script splits the same way, by the engine's own statements;
  any run there, one statement's too, shows its progress in a tab of its
  own, and its results move to their names' tabs when it ends. Where
  nothing tells which statement each result came from (Snowflake,
  BigQuery, InfluxDB 2 with Flux, DynamoDB, Solr, and plans on most
  engines, since a plan runs its text whole), a script's results stay in
  the run's tab, and only a run of one statement takes its name: the
  statement at the cursor, its lens, or a selection of one statement. Per
  engine: [engine-support.md](engine-support.md#named-results).
- **Rename** a tab with a double-click on it, F2, or **Rename** in its menu:
  Enter keeps the name, Esc cancels, and an empty name removes it. A
  renamed tab is named from then on: a statement with that name refreshes
  it. Another tab that had that name goes back to unnamed.

Names are saved with the results when DBine closes
([results-store.md](results-store.md)).

## Picking a value while editing a cell

When you edit a cell of a foreign-key column, or of a column with a fixed
set of values, a list opens under the input with the values it can take.
The list only helps: the input keeps the focus, and you can still type any
value, also one the list doesn't have. It works wherever cells can be
edited (a table's data, and the results of a query on one table), also in
rows you added.

- **A foreign key.** The list shows rows of the referenced table: each
  row's key (a composite key's parts joined with ` · `) and a text label.
  The label is a text column of that table outside the key: the first one
  that leads an index, else the first one that can't be NULL, else the
  first one. When the key is itself a single text column and there is no
  other, the key is its own label; when there is no text column at all,
  rows show only their key.
- **Which rows.** The first 50, ordered by the key. A row whose key has a
  NULL is never offered.
- **Searching.** Typing searches the label column on the server for rows
  that contain the text, ignoring case on almost every engine (HelixDB and
  some Weaviate texts tell capitals apart), 300 ms after you stop typing.
  Each answer is kept while the editor is open, and an answer that comes
  back after a newer search is dropped. Without a label column the list
  shows the first 50 rows and doesn't search.
- **Keys and mouse.** Only ↓ enters the list, ↑ from its first item goes
  back to the input, and Enter picks the highlighted row. Enter with
  nothing highlighted saves what you typed, as without the list; Tab and
  leaving the cell save what you typed too, without picking the
  highlighted row, and Esc cancels. A click picks a row.
- **Composite keys.** The list is offered when every column of the foreign
  key is in the result, on any of them. Picking a row fills each of those
  columns with its own part of the key, in whatever order the result has
  them. A key with a column that can't be edited gets no list.
- **Enumerated columns.** A column whose type lists its values (an `ENUM`,
  ClickHouse's `Enum8` and `Enum16`, a MongoDB validator's `enum`) offers
  them in their declared order. Typing filters them; Enter or a click sets
  the value.
- **SET columns** (MySQL, MariaDB and their variants) show the values with
  checkboxes, the ones the cell holds already checked. Enter on a value
  checks or unchecks it, the input shows the checked values comma-joined in
  their declared order, and Tab or leaving the cell saves them.
- **Engines that bill each query** (BigQuery). A table's first 50 rows are
  read once and kept for five minutes, so opening the editor again on the
  same table doesn't read them again; typing filters those rows without
  asking the server. To search the whole table, choose **Search "…" on the
  server**, the list's last item.
- **The structure is read once.** The first cell edit of a result builds
  its lists from the database's structure (its foreign keys and column
  types), which is read once per database, as the ER diagram and the jump
  by foreign key do, and kept for five minutes. On an engine that bills
  each query and has no foreign keys it isn't read for this, and on MongoDB
  (and FerretDB and Amazon DocumentDB) only the edited collection's
  validator is read.

An engine without the list, or an older driver that doesn't offer it, edits
the cell with a plain input, as before. Per engine:
[engine-support.md](engine-support.md#foreign-key-lookup-and-enum-values).

## Search in results

**⌘F** (Ctrl+F on Windows and Linux) with the focus in a result's grid, or
the magnifier on the results bar, opens a search box over the grid. It works
the same on every engine, in the editor's results, a table's data and a
notebook cell's result.

- **What it searches.** Every row the result brought, not only the ones on
  screen, and every column except vector columns (their cells show a
  preview). It looks at each value's text as the grid shows it; `NULL` is
  not text and never matches (the column filters have NULL / NOT NULL).
  **Aa** tells capitals apart. The search runs in the background, in slices:
  on a result of millions of rows the window keeps responding, the counts
  fill in as it goes and **Searching… 40 %** says how far it is. Typing again
  starts over.
- **Where the matches are.** Under the box, **In 3 of 50 columns:** lists
  the columns with matches and how many each has, most first. A click on one
  limits the search to that column and goes to its first match; another
  click searches all columns again. The matching text is highlighted in the
  cells, and marks beside the scroll bar show where the matching rows are.
- **Going from match to match.** Enter goes to the next one and Shift+Enter
  to the previous one (also the arrows), wrapping around; **3 of 47** says
  where you are. The match becomes the active cell, so ⌘C copies it. A
  column you hid shows again when you go to a match in it.
- **Only rows with matches** leaves the matching rows in the grid, with
  their numbers in the result. **Only columns with matches** leaves the
  columns that have any. Both apply to the grid only: the result is the
  same.
- **Copy and export.** With **Only rows with matches**, copying everything
  copies the rows found and the copy menu says so. The export asks: **The
  rows found** (chosen), the loaded ones, or all of them by running the
  query again.
- **Edits.** Cells can be edited and rows marked for deletion with the
  filter on; each change stays on its row. New rows always show at the end.
- **A cut result.** When the query returned more rows than were fetched
  (**Settings › General › Max rows per query**), the bar says **In the 5,000
  fetched rows**: the search can't see the rest. A table's column filters
  run on the server, over the whole table.

**Esc** in the box, or its ×, closes the search and the grid shows
everything again.

## Find and replace in results

**Ctrl+H** (**⌥⌘F** on macOS, where ⌘H hides the app) with the focus in a
result's grid, or the arrow at the left of the search box, opens a
**Replace with** row under the search. The keys are changed in **Settings ›
Keyboard shortcuts** (Results › Replace in results). It works the same on
every engine whose grid can be edited.

- **What it finds.** The search box's text, with its options: **Aa** tells
  capitals apart, **[ab]** matches only cells whose whole text is the
  search, and **.\*** takes it as a regular expression. With a regular
  expression the replacement can use `$1`…`$n` (groups), `$<name>` (named
  groups), `$&` (the whole match) and `$$` (a `$`); without one the
  replacement is taken as it is. An invalid expression shows **Invalid
  regular expression** and nothing is replaced.
- **Where it replaces.** **All columns**, the **current column** (the
  active cell's) or the **selected cells** (a block, several blocks with ⌘
  or Ctrl, or whole rows by their numbers). The scope is taken when you pick
  it.
- **Replace** replaces the match you are on and goes to the next one
  (with none chosen yet, the first click goes to the next match);
  **Replace all** (Ctrl+Enter / ⌘Enter in the box) first counts the matches
  in the scope, in the background with its progress, and asks: **12 cells in
  9 rows will be replaced**. Both can be cancelled while they run.
- **Only pending changes.** A replacement is a pending change like a value
  typed in a cell: it is highlighted the same way, **Undo change** on the
  cell takes it back, **Discard** drops them all, and nothing reaches the
  database until **Save**, with its usual review of the code. After a
  **Replace all**, **Undo replace** takes back that whole replace. The
  search sees the pending values, so the next match is found in the new
  text.
- **What it leaves as is.** Only text columns change. Cells that aren't
  text (numbers, dates, booleans, arrays, vectors…), `NULL` cells, binary
  data, values the grid doesn't have whole (a long text cut on screen),
  read-only columns and rows marked for deletion are left untouched, and so
  is a cell whose new value would be invalid for its column: a `uuid`,
  `json` or `xml` column that would no longer parse, a value longer than a
  `varchar(n)` or a value outside an enum. The message says how many were
  left and why: **3 left as is: 2 are NULL, 1 would be invalid for its
  column**.
- **Editable results only.** The replace follows the grid's editing rules:
  a table's data, or a query over one table with its key. On a read-only
  result the row stays off and says why.
- **The whole result.** **Replace all** covers every row of the result, not
  only those fetched. When the query returned more rows than **Max rows per
  query**, DBine asks first, then reads the result again on a read-only
  session of its own (it can't write) and keeps every row in the grid, as if
  it had been run with **All rows**; pending changes stay on their rows.
  Where the result can't be read again (a DataFrame SQL cell, a run over
  several databases), it says so and offers to run with **All rows** or to
  replace in the selected cells. **Selected cells** never needs the read.

## Value viewer

**View value…** in a cell's menu, or a double-click, opens the cell in the
value viewer. A double-click opens it on a binary cell, on a value the grid
shows cut, and on a cell that can't be edited; on any other cell it edits
inline, as before. It opens the same way in the editor's results, a
table's data and a notebook cell's result; in the JSON tree view, a field's
**View value**, or a double-click on a field that can't be edited, opens
it.

- **Views.** The viewer offers the ones that fit the value:
  - **Text**: the first 1 MiB of it; **Copy** copies the whole value.
  - **JSON**: the tree, for a JSON object or array of up to 16 MiB.
  - **XML**: indented up to 4 MiB and coloured up to 256 KiB.
  - **Hex**: offset, bytes and characters, 16 bytes per row and 4 KiB per
    page, with buttons to go through the pages.
  - **Image**: PNG, JPEG, GIF, WebP, BMP and SVG, recognized by their bytes
    (an SVG by its text), never by the column's name or type. A picture is
    only ever shown as a picture: an SVG's scripts, event handlers and
    external references never run or load.
- **PDF.** A PDF has no preview: opening it in the system's viewer would
  need an unencrypted temporary file, and DBine never writes query results
  to disk unencrypted. **Save to file…** saves it to open it from there.
- **Whole values.** The grid shows binary values cut at 1 KiB, and some
  engines cut long texts (Oracle's and SAP HANA's at 64 Ki characters).
  When the viewer opens on such a value and the row has a primary or unique
  key in the result, it reads the value again whole by that key, on a
  read-only session of its own, once; closing the viewer cancels the read.
  It reads up to **Settings › General › Value viewer limit**, 64 MiB by
  default (from 1 to 128 MiB), and says so when a value is longer. When it
  can't read the value whole it shows the grid's value and says why: the
  result doesn't come from one table, the column is an expression, the row
  has no key in the result (or a NULL in it), the cell has an unsaved change,
  the row is new, or the engine doesn't read a value by its key (the list is
  in [engine-support.md](engine-support.md#value-viewer)). If no row has the
  key any more, it says so and shows the grid's value.
- **Save to file…** writes a binary value to a file, PDFs and pictures
  included. It's offered only for a whole value (a part of a file would not
  be the file), and it's an export you start: the viewer never writes a file
  on its own.
- **Load from file…** replaces an editable cell with a file's contents: a
  text column takes the file's UTF-8 text, and a binary column its bytes, on
  the engines whose change code writes bytes (see
  [engine-support.md](engine-support.md#loading-a-file-into-a-binary-column)).
  Files up to 16 MiB. It's a pending change like any other edit, applied
  when the changes are saved.
- **Cut values aren't edited inline.** Editing a value the grid shows cut
  would write back only a part of it, so those cells open in the viewer;
  **Load from file…** replaces them whole. The same goes for a document's
  field with a cut value anywhere inside (a BinData past 1 KiB in a
  subdocument, say): editing any part of it, in the grid or the JSON tree,
  would rewrite the whole field, so it's refused with the reason.
- **Big loads and the engine's limits.** A loaded file goes into the change
  script as hex, twice its size. Where the engine caps a statement (Cloud
  Spanner, BigQuery and TDengine at about 1 MB, Apache Cassandra's 16 MiB
  frame), a bigger load is refused before it's sent, naming the limit.

## Editor tabs

### Pinned tabs

**Pin tab** in a tab's menu (right-click), or **Pin or unpin the tab** in the
command palette for the active tab, pins it; **Unpin tab** undoes it.

- A pinned tab moves to the left of its editor group, after the tabs pinned
  before it, and shows only its icon and a small pin; its tooltip says what
  it is. It stands apart from the connection groups.
- New tabs, and tabs dragged along the strip, always land after the pinned
  ones; a pinned tab dragged stays among them.
- **Close others**, **Close all** and closing a connection's tabs leave the
  pinned tabs open. A pinned tab closes with its own **Close** (its menu,
  ⌘W, a middle click) or when its split group closes.
- Pins are saved with the tabs and come back when DBine opens again.

**Keep open**, in a preview tab's menu (its title in italics), keeps it as a
regular tab, as a double click or an edit does.

### Reopen a closed tab

**Cmd+Shift+T** on macOS (**Ctrl+Shift+T** on Windows and Linux), **Reopen
closed tab** in a tab's menu or in the menu of the strip's empty part, or the
same command in the palette, brings back the last tab you closed. Pressing it
again brings back the one before, and so on.

- Each window remembers its last 20 closed tabs. The main window keeps them
  across restarts, with its other tabs.
- Query, project file, saved notebook and object tabs come back: a query tab
  is its saved query, with the text it has now. The tab opens in the focused
  editor group, pinned if it was.
- An untitled notebook doesn't come back, nor do changes you discarded when
  closing.
- A tab whose connection, project, file, notebook, saved query or object
  is gone, or that is open again, is skipped: the next one comes back
  instead. (An object counts as gone when its connection is open and a
  lookup doesn't find it.)
- Closing a file's tab from its **The file no longer exists.** notice
  doesn't remember it.
- **Close others**, **Close all** and closing a connection's tabs remember
  every tab they close. Tabs closed because their connection, project or
  query went away aren't remembered.

The keys can be changed in **Settings › Keyboard shortcuts**.

## Notice when a long query ends

When a query you run from the editor takes at least the threshold and the
window that ran it isn't in front, DBine shows a system notification (the
Notification Center on macOS, the notifications of Windows and of the Linux
desktop):

- **The query finished on «Sales prod» (2 min 05 s)**, or
- **The query failed on «Sales prod»**.

It says only where the query ran and how long it took: never the query's
text, the server's error message or any data. A run you cancel doesn't
notify, nor do plans, notebooks, tasks and other runs.

**Settings › General › Notify when a long query finishes** turns it on or off
(on by default) and sets the threshold in seconds (10 by default, from 1 to
86,400). Linked phones use the same threshold for their **Actividad**
([mobile-companion.md](mobile-companion.md)).

## Keyboard shortcuts

The keys of every action, the editor's included (**Run the selection or
everything**, **Run the statement at the cursor**, **Run step by step**, **Estimated plan**, **Run
with actual plan**, **Format**, **Paste without formatting**, **Comment or uncomment**, **Find and
replace**, **Go to line…**, **Autocomplete suggestions**), are changed in
**Settings › Keyboard shortcuts**:

- The actions are listed by group (General, View, Editor, Results…), each
  with its keys. The search box filters by action or by key.
- Click an action's combination and press the new one; Esc cancels. The
  change applies at once, in every editor and in the macOS menu, and
  travels with the rest of the settings.
- A combination another action uses where both act is allowed, but the row
  shows the conflict and names the other action. A system shortcut (copy,
  paste, undo…) is flagged too: it stops working where the action runs.
- Each row can remove its combination (the action is left without keys) or
  go back to the original one; **Reset all** restores every default.
- The editor's right-click menu shows its run, plan, format, comment, find
  and go-to-line actions with the keys they have now.
