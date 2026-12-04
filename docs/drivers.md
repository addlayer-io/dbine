# How to write a DBine driver

Each engine lives in its own crate, in `crates/drivers/<name>`, and fulfils
the contract of `crates/dbine-driver` (`Driver` and `Session` traits). A crate
can serve several engines that share the protocol: the PostgreSQL one also
serves CockroachDB and Redshift, and the MySQL one MariaDB and StarRocks.
`crates/dbine-drivers` registers them, with one cargo feature per crate.

The UI is built from what each driver declares in `DriverInfo`:

- the connection form, from `fields`;
- the explorer folders, from `object_kinds`;
- the editor language, from `language` and `dialect`.

That's why adding an engine doesn't touch the frontend.

## Crate structure

```
crates/drivers/<name>/
  Cargo.toml     # name = "dbine-driver-<name>"; depends on dbine-driver (path = "../../dbine-driver")
  src/lib.rs     # pub fn drivers() -> Vec<Arc<dyn Driver>>
  src/...        # whatever modules are needed
```

- **`drivers()` is the only mandatory public API.** It returns one `Arc` per
  engine the crate serves. Each engine's id (`DriverInfo::id`) is stable,
  lowercase and without spaces: `postgres`, `cockroachdb`, `mongodb`…
- **Dependencies.** Use `workspace = true` for those already in
  `[workspace.dependencies]` (tokio, serde, serde_json, futures, async-trait,
  chrono, tracing, uuid, rusqlite, reqwest). Any other is declared with its
  version in the crate's `Cargo.toml`.
- **Errors.** `dbine_driver::Error` can't have `impl From<ClientError>`,
  because of the orphan rule. Each crate maps its errors with its own function
  (`fn err(e: X) -> Error`) and `.map_err(err)?`:
  - `Error::AuthFailed`: login rejected.
  - `Error::Connect`: the server can't be reached.
  - `Error::ConnectFailed(ConnectFailure)`: the same, classified (firewall,
    timeout, refused, dns, tls, auth, unknown) with the server's error code
    and the client IP when known. Use it in the connect path when the client
    tells why: `ConnectFailure::from_error` / `from_io` / `from_message` do
    the common cases (SQL Server, PostgreSQL and MySQL use them). The app
    explains each kind; a plain `Connect(text)` is classified from its text.
  - `Error::Query`: the server rejected the statement.
  - `Error::Unsupported`: what the engine doesn't offer.

  Messages the user sees are written in Spanish; if they come from the
  server, they're passed through as they are.

## What to implement

| Method | What it returns |
|---|---|
| `info()` | `DriverInfo`: name, family, language, port, form fields, object kinds. |
| `connect(cfg, database)` | A `Session`: **one** live connection to that database (keyspace, dataset, index…). No pools. With a connection timeout (15–20 s). |
| `server_version()` | Product and version in one line. |
| `list_databases()` | The level below the connection. If the engine has a single space, a single element (`["main"]`, `["default"]`) and `databases_label: ""`. |
| `list_objects()` | `DbObject`s with `kind` = one of the declared `ObjectKindInfo::id`. Exclude system objects. |
| `columns(obj)` | Columns or fields. If the engine has no schema, they're inferred from a sample (e.g. 100 documents): `data_type` is the observed type and `nullable` is `true` if it doesn't appear in all of them. |
| `definition(obj)` | The source code, a mapping or the definition in JSON; `None` if there's nothing to show. |
| `browse_query(obj, limit)` | The text, **in the driver's language**, that shows the object's first rows or documents. The UI runs it with `execute`. |
| `filtered_browse(browse, filters)` | (in `Driver`, with a default implementation) The `browse_query` query with the column filters applied: a `WHERE` in SQL/CQL with the dialect's quotes and literals, or the engine's native filter. `Error::Unsupported` with the reason if it can't be done; the UI then filters the loaded rows. |
| `execute(text, max_rows, out)` | Runs the whole script (see the result format below). |
| `interrupter()` | A function to cancel from another thread when dropping the session isn't enough. Examples: `KILL QUERY`, a cancel request, an HTTP `DELETE` of the job, or the interrupt of a blocking thread. |

### Estimated time of a query

Optional, with defaults that report nothing. A driver that implements them
sets the matching `Capabilities` flag. Both run on the Monitor's session and
must be cheap and read-only; a refusal by the server (no view, no permission)
is `Ok(None)`, not an error.

| Method | What it returns |
|---|---|
| `Session::own_process_id()` | This session's id as `processes` lists it (the server's process, session or connection id), read once before a run. `None` if the engine has none. |
| `Session::statement_progress(id)` | `StatementProgress { percent, remaining_ms, phase, source }` for the statement session `id` is running, or `None`. Polled every 2 s once a statement has run 3 s. Flag: `Capabilities::statement_progress`. |
| `Session::statement_stats(sql)` | `StatementStats { mean_ms, executions, source }` from the engine's own record of past runs of that text, or its plan's estimate in time units (`executions` `0`). It never runs `sql`, and has 1.5 s. Flag: `Capabilities::statement_stats`. |

The plugin protocol carries the three (`OwnProcessId`, `StatementProgress`,
`StatementStats`); a host published before them answers `Unsupported`, which
the app reads as `None`. What the feature shows and each engine's source:
[`query-editor.md`](query-editor.md#estimated-time) and
[`engine-support.md`](engine-support.md#estimated-time).

### Objects by page (the explorer)

The explorer never reads a whole database. It asks for one page at a time
with `list_objects_page(&ObjectQuery) -> ObjectPage` (in
`dbine_driver::objects`):

- a schema's objects of one kind, for a folder of the tree;
- a name search, for completion, the filter's **Enter** and the pickers;
- a lookup by name, for the jumps and hovering a table.

The default answers `Unsupported`, and the app then pages `list_objects`
itself (`objects::page_of`), reading the whole list once. That is correct,
but a database with a million views still waits for the whole list before
showing its one table. A driver that can ask its catalog for less
implements it.

- **Filters**, which combine:
  - `schema` (`None`: any) or `no_schema` (only objects without one);
  - `kind`, or `not_kinds` (everything but those kinds: "Otros");
  - `pattern` (the name contains it, ignoring case);
  - `name` (the whole name, ignoring case).

  Map them to the catalog's `WHERE`, and keep excluding system objects as
  `list_objects` does.
- **Order:** by schema (objects without one first), then by name, both
  ignoring case. Pages must follow each other without gaps or repeats.
- **Paging:** at most `query.page_size()` objects (1,000 by default).
  `next` is an opaque cursor that comes back as `after`: an offset
  (`LIMIT … OFFSET`), the last schema and name (keyset, better on big
  catalogs), or the API's page token. `None` means it was the last page.
- **Engines with an HTTP catalog** (Unity Catalog, BigQuery, Cosmos DB…)
  call its listing per schema with the page size and pass its token
  through as the cursor.
- **Key databases** (`key_search`) don't implement it: their tree searches
  keys instead.

Test it against the engine's container, including a folder of more than one
page and a search, and remove the engine from the pending list in
`docs/engine-support.md` (**Explorer objects by folder**).

### Results

All results are tabular (`QueryOutcome`):

- **Cell format.** Use `out.begin_result(columns)`, `out.push_row(cells, max_rows)`
  and `out.push_affected(n)`. `push_row` already bounds memory: the stream
  keeps being consumed, but only `max_rows` rows are stored.
- **Cell types.** Cells are JSON:
  - `null`, `bool`, numbers with `json_i64`/`json_u64`/`json_f64` (integers
    beyond 2^53 become strings);
  - decimals and dates as strings (dates in ISO format: `2024-01-31 13:45:00`);
  - binaries with `json_bytes`;
  - nested objects or arrays as compact JSON strings.
- **Documents** (Mongo, CouchDB, Cosmos, DynamoDB, Elastic, Solr, Qdrant,
  Chroma, Pinecone, Milvus):
  - one row per document;
  - the columns are the union of the top-level keys, in order of appearance;
  - nested values go as JSON strings.
- **Key-value** (Redis): columns depend on the command. `GET` returns
  `value`; `HGETALL` returns `field, value`; a scalar goes in a `result`
  column.
- **Server messages and warnings** go through `out.info(text)` and
  `out.warning(text)` as soon as they arrive: they stay in order in `out.log`
  and the UI shows them live. `out.messages.push` still works (it counts as
  `info`).
- **Errors and scripts.** If a statement fails, `execute` returns `Err`; what
  ran before stays in `out`. If the engine gives a code, SQLSTATE or position,
  return `Error::Statement` (`ScriptError::new(msg).with_code(…)
  .with_sqlstate(…).at_offset(…)` or `.at_line(…)`, relative to the received
  text; `.fatal()` if the script can't continue).
- **How a script is split.** Declare the dialect in
  `Driver::script_dialect()` (`ScriptDialect::postgres()`, `mysql()`,
  `tsql()`, `oracle()`, `firebird()`, `db2()` or `generic()` with changes):
  quotes, comments, blocks, `GO [N]`, `/`, `DELIMITER`, `SET TERM`.
  If you don't declare it, the preset for `DriverInfo`'s `dialect` is used
  (`ScriptDialect::for_hint`: `postgres`, `mysql`, `mssql`/`sybase`,
  `oracle`, `db2`; the rest, `generic()`). With that, `Driver::script_mode()`
  set to `PerStatement` (or `Batches` for T-SQL) makes the app run statement
  by statement, report each one and continue or stop on an error depending on
  the tab (`script_defaults()` gives the default behavior of the engine's
  tool). `Whole` (the default) passes the entire script to `execute`: for
  engines that need it in a single request. If the server accepts a single
  statement per request and the driver stays on `Whole`, split the script with
  `dbine_driver::sql::split_statements` (SQL) or by lines or documents.
  A `Whole` driver that splits the script itself has to behave like the app
  in the editor: in editor runs the app sets `out.continue_on_error`
  (`Some(true)`: continue after an error, like the engine's console; `None`:
  stop at the first one, which is what Users and permissions, Backups and the
  rest receive) and `out.progress_sink` (each statement that finishes, with
  its results, messages and errors, live). The `steps.rs` pattern of the
  non-SQL drivers (mongodb, neo4j, cassandra, redis…) solves it:
  `Step::start` before each statement and `step.end(out, r)?` after. When a
  statement changes the session's database (`use db`, `:use`,
  `USE keyspace`), set `out.database`: the tab follows it.
- **Manual transactions.** `Session::transaction_state()`,
  `set_autocommit(bool)`, `commit()`, `rollback()` and
  `Driver::supports_manual_transactions()`.

### Read-only

`cfg.read_only`:

- **SQL drivers:** the registry already wraps them in `ReadOnlySession`. If
  the engine supports it, also enforce it on the server side, for example
  with `SET SESSION TRANSACTION READ ONLY`.
- **The rest of the drivers:** they enforce it themselves. They reject with
  `Error::Query` the commands that write (an allowlist of read commands).

### Changes on production

- **Non-SQL drivers:** override `Session::script_changes` and answer with the same allowlist their read-only mode uses: every unit it would refuse is a `Change`, at its place in the text (`Change::at`).
- **SQL drivers:** keep the default. The app applies the read-only guard to each statement of the driver's own split.
- **`Ok(None)`:** the app uses the language default (`changes::default_changes`), where anything it can't tell is a read asks. It must never be read as "no changes".
- It runs once per editor run on a production connection, before anything runs, so it must not run anything on the server (Redis reads `COMMAND` once per session, never inside a `MULTI`).

### Security

- Never concatenate user strings into catalog queries: use parameters, or the
  dialect's identifier quoting helper (`dbine_driver::sql`).
- Secrets (`password` and fields with `.secret()`) arrive in `cfg`; they're
  never logged.

## Connection fields

The shortcuts `Field::host()`, `port()`, `database()`, `username()`,
`password()`, `encrypt()`, `trust_cert()` and `read_only()` are stored in the
typed fields of `ConnectionConfig`. `Field::server_set()` is the full set.

Any other key (`region`, `project_id`, `auth_mode`, `api_key`,
`service_account_json`…) goes to `cfg.options` and is read with
`cfg.option("key")`. If it's a secret, it carries `.secret()`: the UI stores
it in the keychain.

A path field is `Field::file(label)`. When the database is a folder rather than
a file (LanceDB, Faiss), add `.directory()`: the connection form's picker then
chooses a folder. The field's kind stays `file`, so an older app shows its
file picker, the path can be typed, and the code that tells local-file
engines apart by the kind still works. `directory` is sent to the UI only
when it is set.

### Texts in every language

A field's label, help, placeholder and options, the object kinds, the create
menu's templates and the designer's label are written in Spanish. The UI
translates them from `web/src/locales/<lang>/backend.json`, like every other
backend message. After adding or changing one:

1. `DBINE_WRITE_DRIVER_TEXTS=1 cargo test -p dbine --lib every_driver_text`
   reads the drivers' manifests into `web/src/locales/driver.msgids.json`.
2. `python3 scripts/i18n/extract_backend.py` merges them into
   `backend.msgids.json`.
3. The `translator` agent translates what's new, and
   `python3 scripts/i18n/check.py` has to pass.

Product names and examples that stay the same in every language (an ODBC
driver's name, `node1, node2…`) go in `scripts/i18n/driver_texts_as_is.txt`
instead. A text with Spanish words in it is always translated, examples
included: `localhost o https://mi-cluster:9200` becomes `localhost or
https://my-cluster:9200`. The test `every_driver_text_is_in_every_catalog`
fails while any driver text is missing from a catalog.

**Write whole sentences.**
- **How the UI translates:** it matches a backend message as a whole, one line at a time, and translates each `{}` value on its own.
- **Never build a message from Spanish pieces.** Don't put a Spanish word or phrase into a placeholder (`"no se puede {what}"` with `what = "borrar un namespace"`), and don't build a plural in code (`"{n} {piezas}"`). A placeholder takes only names, numbers and values.
- **Fixed text varies, write each variant.** When the fixed text changes with the case, write one whole sentence per case, and let the helper take that sentence.
- **Several sentences go on their own lines.** Join them with `\n`, not with a space.
- **The extractor needs Spanish markers.** It only collects literals with an accent or a common Spanish word (`de`, `la`, `que`, `se`…), so a message without one isn't extracted, and it isn't translated.

## Tests

- **Unit tests** for the pure helpers: value conversion, query building,
  response parsing.
- **Integration test against a real server, if there's a Docker image.**
  - Put it in `tests/integration.rs`, marked `#[ignore]`, and have it read the
    URL from a `DBINE_TEST_<ENGINE>_URL` environment variable.
  - Containers: name `dbine-test-<engine>`, a high free host port, and remove
    it when done (`docker rm -f dbine-test-<engine>`).
  - **Never** touch containers that don't start with `dbine-test-`: they
    belong to other projects.
- To validate the crate:
  - `cargo check -p dbine-driver-<name>`
  - `cargo test -p dbine-driver-<name>`
  - `cargo clippy -p dbine-driver-<name>`

## Engines without a native Rust client

For engines that only have the vendor's JDBC or ODBC driver (DB2, Sybase,
Informix, Teradata, Hive, Vertica…), the `odbc` crate is used. It relies on
the driver manager (unixODBC on macOS and Linux, the native one on Windows)
and on the ODBC driver the user installs. In those cases the form asks for
the ODBC driver name or a DSN.

## Third-party native libraries: downloaded on use

A driver that relies on a large third-party native library (C or C++) doesn't
bundle it inside the app: it downloads it the first time someone uses it and
loads it at runtime. Whoever doesn't use that engine doesn't pay for its
weight. It's the same strategy as the built-in AI model.

Today it applies to DuckDB (`crates/drivers/duckdb/src/loader.rs`; the
shared library stays out of the executable):

- **What is downloaded:** the official DuckDB build for the platform
  (`duckdb-shared-libs-<platform>.tar.gz` from its GitHub releases), with the version and
  SHA-256 fixed in the code. It includes `parquet`, `json` and `icu`, so the
  files preset works without further downloads.
- **When:** on the first `connect`. The download resumes if it's cut off, the
  SHA-256 is verified and it ends up in
  `<app data>/components/duckdb-<version>/`. On macOS only the machine's
  architecture is stored.
- **How the user sees it:** the connection node shows "Downloading DuckDB,
  this one time only… 45%" instead of "Connecting…". Progress arrives through
  the `component-download` event (`dbine_driver::runtime::report_progress`).
- **How it's loaded:** the `duckdb` crate is compiled with
  `loadable-extension`, which routes every C API call through a function
  table; `loader` fills it from the library with `libloading`
  (`src/api_table.rs`). The rest of the driver uses the crate as usual.
- **Without internet:** the `DBINE_DUCKDB_LIB` variable points to an
  already-downloaded library.
- **When updating DuckDB:** bump the `duckdb` crate, change `VERSION` and the
  sizes and SHA-256 of `ASSET` in `loader.rs`, and regenerate `api_table.rs`
  if it doesn't compile (the command is in its header). The crate is DBine's
  copy in `vendor/duckdb`: replace it with the new version's published
  sources and apply again the patches in its `PATCHES.md` that upstream
  doesn't have yet.
- **Signed macOS:** if the app is signed with the hardened runtime, it needs
  the `com.apple.security.cs.disable-library-validation` entitlement to load a
  library signed by another team.

A new engine that depends on a third-party native library follows the same
path: the folder and the progress come from `dbine_driver::runtime`.

## Downloadable drivers

In release builds, each driver crate (except those in
`dbine_drivers::BUILT_IN`) is compiled as a separate program that the app
downloads on use, and the release app doesn't compile it
(`--no-default-features --features plugins`). A new crate needs its feature in
`crates/dbine-plugin-host/Cargo.toml` too, and a new contract method needs
its forwarding in `crates/dbine-plugin`. Details:
[`on-demand-drivers.md`](on-demand-drivers.md).
