# DBine

[![Latest release](https://img.shields.io/github/v/release/addlayer-io/dbine?label=release)](https://github.com/addlayer-io/dbine/releases/latest)
[![License: Apache 2.0](https://img.shields.io/github/license/addlayer-io/dbine)](LICENSE)
![Platforms: macOS · Windows · Linux](https://img.shields.io/badge/platforms-macOS%20%C2%B7%20Windows%20%C2%B7%20Linux-informational)
[![Downloads of the app (installers and updates, not drivers)](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Faddlayer-io%2Fdbine%2Fbadges%2Fdownloads.json)](https://github.com/addlayer-io/dbine/releases)
[![Homebrew: brew install --cask addlayer-io/tap/dbine](https://img.shields.io/badge/homebrew-brew%20install%20--cask%20addlayer--io%2Ftap%2Fdbine-FBB040?logo=homebrew&logoColor=white)](https://github.com/addlayer-io/homebrew-tap)
[![Security: open findings (OSV-Scanner, Trivy, CodeQL, claude-security)](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2Faddlayer-io%2Fdbine%2Fsecurity-status%2Fstatus.json)](https://github.com/addlayer-io/dbine/blob/security-status/STATUS.md)
[![OpenSSF Scorecard](https://img.shields.io/badge/dynamic/json?url=https%3A%2F%2Fapi.scorecard.dev%2Fprojects%2Fgithub.com%2Faddlayer-io%2Fdbine%3Fformat%3Djson&query=%24.score&label=OpenSSF%20Scorecard)](https://scorecard.dev/viewer/?uri=github.com/addlayer-io/dbine)
[![OpenSSF Best Practices](https://www.bestpractices.dev/projects/15765/badge)](https://www.bestpractices.dev/projects/15765)

**DBine** is a desktop multi-engine database manager from AddLayer. One app
works with **140+ databases and cloud services**: relational, analytical,
document, key-value, graph, time-series, search and vector databases. It runs
on Windows, macOS and Linux.

![DBine overview: an explorer with connections to many engines, a password taken from Azure Key Vault, the query editor with autocompletion and results, a notebook joining two databases into a chart, and a schema compare](docs/media/dbine-overview.gif)

## Install

- **macOS (Homebrew):** `brew install --cask addlayer-io/tap/dbine`
- **Windows (winget):** `winget install AddLayer.DBine` (it installs the
  version published in winget; DBine then updates itself to the latest).
- **Linux:** `.flatpak`, `.AppImage`, `.deb` and `.rpm` packages in
  [Releases](https://github.com/addlayer-io/dbine/releases/latest).
- **All platforms:** installers on [dbine.com](https://dbine.com/?utm_source=github&utm_medium=readme#download).

More options in [Download](#download).

![DBine: the explorer with PostgreSQL, SQL Server, Redis and Elasticsearch connections, the SQL editor and results](flatpak/screenshots/workbench.png)

It is built with **Tauri 2**, a **Rust** core and a **Vue 3 + Element Plus**
UI. The interface is a VS Code-style workbench. Each engine is its own crate
and queries are organized inside each database.

## What it does

### Explorer and connections

- **Tree per connection and per database.** The first node of each database is
  **Queries**, with that database's saved queries. This way loose tabs don't
  pile up. Below come the engine's own objects: tables, views, routines,
  collections, indexes, keys, nodes…
- **Explorer cache.** When a connection opens, databases, objects and columns
  appear instantly with what was there last time, and the server updates them
  (the server always wins). It only stores names and structure.
  Details: [`docs/explorer-cache.md`](docs/explorer-cache.md).
- **Explorer filter** that finds objects in folders that aren't open, by name
  (the cache at once, then the server) and, optionally, inside their code
  (views, routines, Power BI measures and tables). Details:
  [`docs/explorer-cache.md`](docs/explorer-cache.md#the-filter).
- **Dependencies and lineage:** what an object uses and what uses it (tables,
  views, routines, foreign keys and sources outside the database), as a list
  or as a lineage diagram that opens level by level. The lineage also crosses
  connections: it follows an outside source into the connection that holds it
  (from a Power BI table to the SQL database it reads, for example) and shows
  which Power BI tables read an object. Details:
  [`docs/engine-support.md`](docs/engine-support.md#dependencies) and
  [lineage across connections](docs/engine-support.md#lineage-across-connections).
- **Folders and groups**, for example per client or per environment. They can
  be nested and colored, and servers are moved between them by dragging.
- **Sample databases** to try DBine before connecting your own: a store in
  SQLite, the same data with differences in DuckDB, CSV and Parquet files, and
  a tour notebook that crosses them. Details:
  [`docs/sample-databases.md`](docs/sample-databases.md).
- **Import connections** from DBeaver, DbGate, DataGrip / JetBrains, Azure Data
  Studio and SSMS, or by pasting connection URLs. DBine reads those tools'
  files, shows what it found and saves the ones you pick. Passwords go
  straight to the system keychain, without passing through the interface.
  From DBeaver and DbGate the SSH tunnel comes along.
- **Databases in local containers:** at startup DBine finds the databases
  running in Docker (or Colima, OrbStack, Podman…) that aren't saved yet and
  offers to import them, with the user and password their image's variables
  give, into a `Docker` folder. Also on demand from Import connections and
  the command palette. Details: [`docs/docker-detection.md`](docs/docker-detection.md).
- **SSH tunnels:** any connection to a network engine can go through an SSH
  server, even through a chain of bastions, with a password, a private key or
  the SSH agent, or from a `Host` of `~/.ssh/config`, with `ProxyJump` and `ProxyCommand`.
  Each server's fingerprint is verified against `known_hosts`
  or confirmed the first time. The password and the key passphrase never go
  into the state file or the logs. Everything opened on a connection shares a
  single tunnel, which reopens by itself if it drops. Details:
  [`docs/ssh-tunnels.md`](docs/ssh-tunnels.md).
- **AWS SSM and Kubernetes:** reach a server through an AWS Systems Manager
  managed node (Session Manager port forwarding, also to an RDS endpoint
  behind it) or through `kubectl port-forward` to a pod, service or
  deployment, with the user's own AWS profile or kubeconfig. Details:
  [`docs/networking.md`](docs/networking.md).
- **Cloud sign-in** for managed PostgreSQL and MySQL: AWS IAM (RDS, Aurora),
  Google Cloud IAM (Cloud SQL, AlloyDB) and Microsoft Entra ID (Azure
  Database). DBine makes a new token before every connection from the
  computer's own credentials (AWS profiles and SSO, gcloud, az), so short-lived
  tokens are never pasted; they stay in memory only. Details:
  [`docs/cloud-authentication.md`](docs/cloud-authentication.md).
- **Passwords from a command or a secret manager:** any secret field of any
  engine, and the SSH tunnel's, can come from a command, 1Password, HashiCorp
  Vault (or OpenBao), AWS Secrets Manager, AWS Parameter Store, Azure Key
  Vault, Google Secret Manager, a KeePass database, Zoho Vault, Bitwarden,
  Bitwarden Secrets Manager, CyberArk (Conjur and the Central Credential
  Provider) or Delinea Secret Server, resolved at each connection and kept in
  memory only; also database credentials HashiCorp Vault makes for the
  connection (revoked when it closes). A definition that came
  from elsewhere (an import, a restored backup) runs only after it's
  confirmed on the computer. Details:
  [`docs/secret-sources.md`](docs/secret-sources.md).
- **Copy connection string:** a saved connection as the string an
  application uses, in the formats of its engine (URI, ADO.NET, JDBC,
  SQLAlchemy, ODBC, libpq, Node.js, Go), with its TLS and sign-in settings,
  for any database. The password goes in only when asked for, resolved at
  copy time; otherwise a placeholder. Details:
  [`docs/connection-strings.md`](docs/connection-strings.md).
- **Database context menu:**
  - new query, new table with a designer (and modify an existing one), new objects from templates;
  - ER diagram, generate script, export or import the database, run a script
    file;
  - compare schemas, migrate, clone or sync, and Profiler;
  - create or delete the database, copy its name or the server's;
  - **create a database with each engine's advanced options** (collation,
    files, replicas, retention…), with the script in view. Details:
    [`docs/create-databases.md`](docs/create-databases.md).
- **Create and drop schemas**, with their owner and permissions in the same
  script, which is reviewed before running it. Details:
  [`docs/schemas.md`](docs/schemas.md).
- **Read-only connections**: DBine blocks everything that isn't a read.

### Monitor and Profiler

- **Server monitor**, by right-clicking the connection: CPU, memory, sessions
  and activity, on the engines that expose them.
- **Processes**, in the Monitor: the live list of sessions and running
  queries, with filters, highlighted locks, and the option to cancel a query
  or terminate a session. Details: [`docs/processes.md`](docs/processes.md).
- **Costly queries**, in the Monitor: the statements that cost the server the
  most, with their waits and plans where the engine keeps them, and which ones
  got worse. On relational, document, key-value, graph, analytics and
  time-series engines that keep these statistics. Details:
  [`docs/top-queries.md`](docs/top-queries.md).
- **Profiler**, by right-clicking a database: a tab with all the queries any
  client runs on that database, live, like SQL Server's Profiler. For each one
  it shows the time, the duration, the text, the database, the user, the
  client, the rows and the error, with filters and the option to open it in a
  query.
  - If the engine records every query (Extended Events in SQL Server,
    `system.profile` in MongoDB, query histories or logs), DBine reads what's
    new every second. If it only shows what is currently running, it samples
    every 100 ms, and the tab warns that shorter queries may not appear.
  - If the engine needs something enabled to capture, DBine enables it on
    start, shows it in yellow and restores it on stop or on close. On
    read-only connections it changes nothing on the server.
  - **CPU, reads and writes** of each query, on the engines that report those
    figures and in their own unit (pages, blocks, rows, bytes, documents or
    keys). When identical queries are grouped, the average, minimum, p95 and
    maximum are shown, and they can also be used to filter.
  - Per-engine details: [`docs/engine-support.md`](docs/engine-support.md#profiler).

### Editor and results

- **Saved queries.** They save themselves as you type. Each tab has its own
  session, so `SET`s, temporary tables and transactions persist between
  runs.
- **Preview tabs**, as in VS Code. Double-clicking a tab shows its query or
  object in the tree, and "Go to database" opens that database's menu.
- **Several windows in the same instance,** from the Dock, the taskbar or the
  menu. They share connections, queries and settings. Details:
  [`docs/windows.md`](docs/windows.md).
- **CodeMirror 6 editor**, with each engine's dialect and table and column
  autocompletion, syntax errors underlined as you type, and a server syntax
  check that runs nothing. It expands `*`, writes JOIN conditions from foreign
  keys, adds table aliases, completes INSERT and UPDATE column lists and shows
  each function's parameters as you type. It runs the selection or the
  statement under the cursor, and it can be cancelled with each engine's
  native mechanism.
- **Script execution** on every engine: the script is split statement by
  statement respecting each engine's terminators, server messages arrive live
  and in order, errors come with their code and line, there are manual
  transactions per tab where the engine has them, and cancelling keeps the
  session. Details: [`docs/script-execution.md`](docs/script-execution.md).
- **Cell editing:** when a cell is modified, the update code is generated in
  the engine's language. DBine doesn't run it: it appends it to the query and
  you decide. Editing a foreign-key cell lists the referenced rows to pick
  from, and enum columns offer their values.
- **Value viewer:** a cell opens as text, a JSON tree, indented XML, hex or an
  image (PNG, JPEG, GIF, WebP, BMP, SVG); binary and long values the grid
  shows cut are read whole by the row's key, saved to a file, or replaced
  from one.
- **Add rows and documents:** new rows are added to the pending changes
  together with edits and deletions, and the insert code comes out in each
  engine's language (SQL, Redis commands, `insertMany`, Cypher…). Document
  engines add one or several documents from a JSON editor, also in empty
  collections.
- **Virtualized grid** with several results per run and messages.
- **Result tabs:** earlier runs keep their results in tabs with their query
  and time; a pinned result isn't replaced by later runs. They're kept,
  encrypted on your computer, when DBine closes or crashes, and each editor
  shows them again when it opens. Details:
  [docs/query-editor.md](docs/query-editor.md#result-tabs).
- **Column filters** on a table's data (values, ranges, nulls, text). They are
  applied on the server, with each engine's own filter.
- **Search in results:** searches every loaded row and column, highlights the
  matches, lists the columns they're in with how many, and can leave only the
  matching rows and columns. Details:
  [docs/query-editor.md](docs/query-editor.md#search-in-results).
- **Copy results** in 10 formats: with or without headers, CSV, JSON, JSON
  Lines, YAML, INSERT, UPDATE, Mongo inserts… The default format for ⌘C is
  configurable.
- **Export results** to CSV (with `,`, with `;` or for Excel), TSV, JSON,
  JSONL, SQL, XLSX and XML. The export reruns the full query in streaming, so
  it isn't limited to the rows on screen.
- **Charts** of results with Apache ECharts.
- **Pivot tables** of results over the whole result, with row and column
  totals, a colour scale and export to CSV or Excel.
- **JSON tree view** of results, designed for document databases and available
  on every engine: it unfolds nested fields and JSON columns, with search in
  keys and values, types per field and large arrays grouped.
- **Graphical execution plans**, in the style of Management Studio: estimated,
  actual or both, with what to look at first, each operator's own time, row
  misestimates, a flame graph, totals per table and export to PNG, SVG or
  HTML with the values hidden. Details:
  [`docs/execution-plans.md`](docs/execution-plans.md).
- **Search the database:** a text in object names, column names and the code
  of views, routines and triggers, with results as it progresses. Details:
  [`docs/search.md`](docs/search.md).
- **Find in files:** a text or a regular expression in the project files, the
  Library and the saved queries at once, with each hit's line. Details:
  [`docs/find-in-files.md`](docs/find-in-files.md).
- **Run on several databases:** the editor's code on several databases of a
  connection at once, with the results together in one grid with a `base`
  column. Details:
  [`docs/multi-database-queries.md`](docs/multi-database-queries.md).
- **Code quality:** the editor flags slow queries, results that are probably
  not the expected ones and changes that affect more rows than intended, with
  the rules of each engine family, without querying the database. Details:
  [`docs/code-quality.md`](docs/code-quality.md).
- **Query builder:** builds a `SELECT` (or its CQL equivalent) on a canvas with
  tables, joins, aggregates, ordering and filters, with the engine's SQL.
  Details: [`docs/query-builder.md`](docs/query-builder.md).
- **Optimize query:** equivalent rewrites by rules and by AI, indexes suggested
  from the plan and a read-only comparison of times and results. Details:
  [`docs/query-optimizer.md`](docs/query-optimizer.md).

### Design and structure

- **Table designer** adapted to each engine. In Mongo it designs collections,
  with validation; in each engine it uses its own types, identities, indexes
  and keys.
- **ER diagram** of the database:
  - with relationships, search and filtering by one or several schemas;
  - with a "keys only" mode, minimap and export to SVG or PNG;
  - with automatic layout that handles hundreds of tables;
  - saved per database with the tables you pick, positions, zoom and notes;
  - editable: tables, columns and relations, applied through a reviewed script.
- **Script generator** for the database, choosing what to include: DROP,
  CREATE, indexes, foreign keys, views and routines, data and triggers. It
  comes out in the right order for restoring, with each engine's adjustments
  (for example, `IDENTITY_INSERT` in SQL Server or resynchronizing sequences
  in PostgreSQL). It can also write one file per object into a folder, in run
  order, that schema compare reads.
- **Migrate, clone and sync databases:** "Migrate…" in a database's menu moves
  its tables and data to another database, even of another engine. Only the
  modes that work for that pair of engines are enabled:
  - **Migrate (convert),** between any pair of engines: converts types,
    default values, keys, indexes and names, shows a report of every change and
    copies the data.
  - **Clone,** between databases of the same engine: leaves the target
    identical to the source, with schemas, types, partitions, indexes,
    constraints, sequences, views, routines and triggers. On SQL Server and
    Azure SQL, and on PostgreSQL, TimescaleDB, KingbaseES, AlloyDB, Cloud SQL,
    Aurora, EDB and Fujitsu.
  - **Sync,** on tables that already exist in the target: compares by key and
    inserts, updates and deletes only the rows that differ, in one transaction
    per table. On SQL Server and Azure SQL, and on PostgreSQL, TimescaleDB,
    YugabyteDB, KingbaseES, AlloyDB, Cloud SQL, Aurora, EDB and Fujitsu, with
    PostgreSQL 11 or later.
  - The copy uses each engine's native bulk load (INSERT BULK, binary COPY,
    LOAD DATA, DuckDB's Appender…) or batched INSERT where there is none. It
    moves several tables at once with bounded memory and shows the progress and
    rows per second of each. The source is opened read-only and the data
    arrives without loss.
  - If the app closes midway, the run is resumed later without copying the
    already finished tables again.
  - **Saved migrations:** each database has a "Migrations" node with the ones
    started from it. The configuration saves itself and travels with cloud
    sync, and each run is kept in its history so it can be reopened, resumed
    or repeated.

  Details: [`docs/migration.md`](docs/migration.md).
- **Compare schemas:** "Compare schemas…" in a database's menu shows two
  databases side by side, in the style of WinMerge. They can be on different
  connections, and even on different engines, or against a schema snapshot, a
  scripts folder or a git revision, with an HTML or Markdown report.
  - It compares tables, views, procedures, functions and triggers. It
    highlights what differs in columns, indexes, foreign keys and the primary
    key, and the lines of code that differ.
  - With the `→` and `←` arrows, changes are passed from one side to the
    other, per object or per column, with undo.
  - An object can also be deleted from one side without passing it from the
    other, and before running you see what depends on it.
  - "Sync" generates the script of that side's engine (`CREATE`, `ALTER`,
    `DROP`) in the right order, and warns if something may lose data or fail.
    It opens as a query or runs with confirmation.
  - It points out columns and tables that look renamed, so they're renamed and
    keep their data instead of being dropped and added. With the AI it also
    finds renames whose names don't look alike, and the assistant can review
    the script, measuring its risks with reads you approve, or summarize it.

  Details: [`docs/schema-compare.md`](docs/schema-compare.md).
- **Command line:** `dbine compare`, `snapshot`, `export`, `docs` and `run`
  from a terminal or CI, with the saved connections, JSON output and exit
  codes. Details: [`docs/cli.md`](docs/cli.md).
- **Compare data:** compares the rows of two tables or collections, on the same
  connection, on different connections or on different engines. It pairs them
  by the primary key, or by the columns you choose, and compares values by what
  they are worth and not by how each engine returns them.
  - It compares whole tables, millions of rows included: big ones go through
    a local DuckDB database, encrypted and deleted when the comparison ends.
    It shows the rows read as it goes and can be cancelled.
  - It shows the rows that differ, with each value marked, and the ones that
    are on one side only. For each row you choose which way it goes: update,
    insert or delete. Deletions are never chosen automatically.
  - It generates one script per side that changes, in its engine's language,
    which can be copied, opened in a query or run. Then it compares again.
  - It warns if the two tables aren't the same, if there are duplicate keys or
    if more than 1,000,000 rows differ (the script then covers the first
    ones). Read-only connections reject the script.
  - It compares on every engine. Applying the changes depends on what the
    target allows writing: Drill, for example, has no INSERT, UPDATE or DELETE.
  - With the AI it explains what the differences have in common (a time zone,
    a rounding, a sync running late), filters them from a request in words and
    suggests a key for a table without one. The AI gets counts, names and
    types, never the rows.
  - It also compares the whole results of two queries, each on any connection
    and in its engine's language: a Power BI measure against the `SUM` in the
    database it comes from, for example, with a tolerance for numbers. It is
    read-only, and it refuses a result the engine cut rather than compare it
    partially.

  Details: [`docs/data-compare.md`](docs/data-compare.md).
- **Configuration compare:** compares two servers' configuration, or a server
  and a snapshot of how it was: every setting the engine reports, the
  extensions, plugins and modules with their versions, and the version and
  edition.
  - It compares values by their meaning (`4096 kB` and `4MB`, `on` and
    `true`), marks what needs a restart, what is waiting for one and what
    can't change, and hides by default the settings that differ on every
    host by nature (paths, ports, addresses).
  - Secrets such as connection strings with passwords are compared by hash:
    never shown, exported or stored.
  - It writes the engine's own script that makes one side like the other
    (`ALTER SYSTEM SET`, `SET PERSIST`, `sp_configure`, `CONFIG SET`…), with
    values in the target's unit and warnings for restarts and settings only a
    configuration file sets. It opens in a query tab: DBine never runs it.
  - Snapshots are kept encrypted on the machine. Reports export to HTML and
    CSV.

  Details: [`docs/config-compare.md`](docs/config-compare.md).
- **Clone table:** from the explorer, a table, collection or index is cloned
  next to the original, with a name carrying the date and time that can be
  changed.
  - It copies columns, primary key, constraints, indexes and foreign keys, and
    the data with the transfer engine, preserving identities. It can also clone
    the structure only.
  - The clone comes out exact or it isn't created: if something can't be
    copied identically, or if you stop it, what was created is deleted. The
    original table is never touched.
  - It is available on every engine with tables or collections that have rows
    of their own. Not on graph or key-value engines, ksqlDB, CouchDB or
    InfluxDB 2 and 3. Details:
    [`docs/engine-support.md`](docs/engine-support.md#clone-table).
- **Import** CSV, TSV, JSON, JSONL, XLSX and XML into a new or existing table,
  with column mapping; into an existing table it can match rows by a key and
  update the ones already there, insert only the new ones, or both.
- **Run a large script file** in parts, for example to restore a dump.
- **Test data:** fills a table with made-up but plausible rows, respecting
  keys, lengths and foreign keys. Details:
  [`docs/test-data.md`](docs/test-data.md).
- **Document the database:** a data dictionary in HTML or Markdown, with
  tables, keys, indexes, routine code, dependencies and an entity-relationship
  diagram. Details: [`docs/database-docs.md`](docs/database-docs.md).
- **Data subset:** copies some rows of a table to another database, with the
  parent rows they need, and masks personal data. Details:
  [`docs/data-subset.md`](docs/data-subset.md).
- **Vectors (embeddings):** reads, edits, indexes, compares and moves vector
  columns and vector indexes in the engines that have them, from pgvector and
  MongoDB Atlas to Oracle, SQL Server, Elasticsearch, Redis and more, and keeps
  them through migration, clone and compare. Details:
  [`docs/vectors.md`](docs/vectors.md).
- **Vector search and embeddings map:** finds the rows nearest to a row, a
  vector or a text (turned into a vector by the built-in models or the AI
  provider you set up), with the engine's own query, and draws a table's
  vectors on a 2D or 3D map with clusters. Details:
  [`docs/vectors.md`](docs/vectors.md#vector-search).

### Administration

- **Users and permissions:** a tab with the server's users and roles (or the
  database's, where they are per database). For each one it shows its roles and
  its permissions, direct or inherited from a role, including denied ones.
  - Users and roles are created, passwords are changed, login is enabled or
    disabled, and permissions on the database, a schema or an object are
    granted or revoked.
  - Each change becomes an engine script that is reviewed before running it.
    The password doesn't appear in the preview and these scripts are not kept
    in the history.
  - It is available on the vast majority of engines. The ones without their
    own users don't have it, such as SQLite, DuckDB or DynamoDB. Details:
    [`docs/users-and-permissions.md`](docs/users-and-permissions.md).
- **Actions according to the user's permissions:** before offering backups,
  restores, the Profiler, terminating sessions, creating or deleting databases
  or managing users, DBine asks the server whether the connected user can do
  it. If they can't, the action appears disabled and says which permission is
  missing. If the engine doesn't allow knowing it for certain, it stays
  enabled.
- **Backups**, in one tab per database:
  - DBine copies on every engine: a local script with the structure and, if you
    want, the data, with its history on this machine, which is restored into
    the same database or another one;
  - server backups where the engine has them (SQL Server, Oracle, SAP HANA,
    ClickHouse, Snowflake, BigQuery, Elasticsearch, Redis, among others), with
    their history and the script to make, restore or delete a backup, which is
    reviewed before running it.

  Details: [`docs/backups.md`](docs/backups.md).
- **Scheduled tasks:** scripts, exports, schema comparisons, schema
  snapshots, backups, database documentation, an AI agent that checks your databases and reports, and
  emails that run by themselves with DBine closed, with a system
  notification, history and prior approval of anything that changes data. Details: [`docs/scheduled-tasks.md`](docs/scheduled-tasks.md).
- **Server jobs:** each server's own scheduled work next to DBine's tasks —
  SQL Server Agent, Oracle DBMS_SCHEDULER, pg_cron, pgAgent, TimescaleDB,
  Snowflake tasks, Databricks jobs, Power BI refreshes, MySQL events and more — with their steps
  and run history, and run now, stop, enable or script them where the engine
  allows it. Details: [`docs/server-jobs.md`](docs/server-jobs.md).

- **Health check:** reviews a database and lists what deserves attention by
  severity, with each engine's own checks and fix scripts that are reviewed
  before running them. Details: [`docs/health-check.md`](docs/health-check.md).
- **Database properties:** shows what the engine reports about a database and
  changes what it allows, with the script and the warnings in view. Details:
  [`docs/database-properties.md`](docs/database-properties.md).

### Script library

A DBA's reusable scripts ("Reindex a table", "Blocking sessions"…) are kept in
their own view, with the ⭐:

- **Per engine, not per database:** each script belongs to one or more
  engines, so a MongoDB script doesn't get mixed with a SQL Server one.
- **On opening,** it is copied into a query of the active database and asks for
  its `{{parameters}}`, with suggestions from that database's tables.
- **Organization:** folders and search.
- **Import and export:** brings in the folder of `.sql` files you already have
  in one go, and exports it the same way.

Details: [`docs/library.md`](docs/library.md).

### Cloud sync

A backup of connections, folders, queries, preferences and passwords. It is
stored **end-to-end encrypted** with a passphrase chosen by the user
(XChaCha20-Poly1305 + Argon2id) and stays in **their own account**:

- Google Drive, in the app's private folder;
- OneDrive, in the app's folder;
- or any folder, such as iCloud or Dropbox.

It syncs by itself, resolves conflicts without losing data and allows
recovering everything on another machine. AddLayer has no servers for this and
never sees the data. Details: [`docs/sync.md`](docs/sync.md).

### AI assistant

A chat in the right sidebar (⌘I). It writes queries, explains or fixes the
editor's one and answers about the database's structure.

- **Changes only with your approval.** The user chooses whether to add its
  code to the open query or replace the editor's content with it, and whether
  to run it. When asked to make a change, it shows the exact code and runs it
  only once approved; a setting turns approvals off, and read-only or `prod`
  connections are never changed.
- **Analyze with AI on a failed query:** when asked, it explains why the query
  failed and proposes a fix, shown as a diff over the editor, to accept or
  reject. It sends the SQL that ran, the error and the database's structure.
  It never sends result rows, though a server's error message can quote a
  value (a duplicate key, for example).
- **It uses what is on the machine:**
  - the **built-in model** (llama.cpp with Qwen2.5-Coder 3B or 7B), which runs
    locally and is downloaded only once, the first time it is used;
  - Ollama or LM Studio;
  - Claude Code or Codex with the user's account, without tools;
  - or the user's own API key for OpenAI, Anthropic, Azure OpenAI, Google
    Gemini, xAI Grok or any OpenAI-compatible server, billed by the provider to
    the user's account. The key stays encrypted on the machine.
- **It never sends data rows.** As context it receives the engine, the
  structure and the editor.
- **Contexts:** notes per connection or database, and instructions for every
  conversation, that it gets in each new message. They guide it; they never
  change what it's allowed to do.
- **Also outside the chat:** the query optimizer, schema compare and data
  compare use the same provider for their suggestions.

Details: [`docs/ai-assistant.md`](docs/ai-assistant.md).

### MCP server

DBine can work as a local MCP server, so assistants such as Claude Code,
Codex, Cursor, Claude Desktop, VS Code or Windsurf work with your connections
while DBine is open. It ships turned off.

- **Four levels per connection:** Disabled (the assistant doesn't see it),
  Schema (structure only, no data), Read (also sample rows, read-only queries
  and estimated plans) and Write. The default level is Schema, and connections
  tagged `prod` or read-only never go beyond Read.
- **Every write is approved:** DBine comes to the front and shows the client,
  the connection, the database and the exact code to approve or reject it. If
  you don't answer within 2 minutes, it is rejected and nothing runs. One
  setting, for every AI, turns approvals off.
- **One token per client,** revocable separately. DBine listens only on this
  machine and rejects requests that come from browser pages.
- **Local activity log** with the last 10,000 calls, filterable by client or by
  connection. It doesn't store passwords or secrets.

Details: [`docs/mcp.md`](docs/mcp.md).

### Phone app (Android)

A companion app, paired with DBine by scanning a QR code, to follow your
databases away from the computer. It works while DBine is open.

- It shows each connection's Monitor, blocking chains, running statements and
  health check, plus the queries running in DBine's editor and the scheduled
  tasks with their runs.
- It notifies you when a long query finishes and when a scheduled task fails or
  raises an alert.
- With permission given to that phone, it ends sessions, cancels queries, and
  runs or cancels tasks, each action confirmed with the phone's biometrics or
  PIN.
- Connections and passwords stay on the computer, and the channel is
  end-to-end encrypted. It works on the local network; access from outside it
  is optional, through your own relay or iroh's public servers.

Details: [`docs/mobile-companion.md`](docs/mobile-companion.md) and
[`docs/mobile-security.md`](docs/mobile-security.md).

### Security

- Passwords and other secrets are stored **encrypted** (XChaCha20-Poly1305) in
  a separate file, with a random key that lives in the **system keychain**
  (Keychain, Credential Manager, Secret Service). It is a single keychain item
  for the whole app: the system asks for permission once, not once per
  connection. They never go into the state file or the logs.
- The local state is a SQLite file in the app's configuration folder.

### Updates

- **It updates itself** on macOS, Windows and with the Linux AppImage: it
  downloads the new version, verifies its signature and restarts to finish,
  without cutting background runs without asking. With the `.deb` and `.rpm`
  packages, it notifies and offers the release page.

Details: [`docs/updates.md`](docs/updates.md).

## Engines

Each engine is a crate in `crates/drivers/`. Every new feature has to work on
all of them. The exceptions, with their reason, are in
[`docs/engine-support.md`](docs/engine-support.md).

| Family | Engines |
|---|---|
| Relational | SQL Server · PostgreSQL · CockroachDB · YugabyteDB · TimescaleDB · Greenplum · KingbaseES · Denodo · MySQL · MariaDB · TiDB · OceanBase · SingleStore · SQLite · libSQL / Turso · Oracle · Oracle Autonomous · Firebird · SAP HANA · Aurora DSQL · Cloud Spanner · ODBC (Db2, Sybase ASE, SQL Anywhere, Informix and more) |
| Analytical | DuckDB · CSV / Parquet / JSON files · ClickHouse · Trino · Presto · Starburst · BigQuery · Athena · Snowflake · Databricks · Redshift · StarRocks · Doris · Databend · Hive · Impala · Drill · Dremio · Calcite Avatica · Flight SQL · Teradata · Vertica · Exasol · Netezza · Ocient · Power BI (semantic models, with Microsoft Fabric) |
| Document | MongoDB · CouchDB · Couchbase · Azure Cosmos DB |
| Key-value | Redis · Valkey · Dragonfly · DynamoDB · etcd |
| Graph | Neo4j · Memgraph · Amazon Neptune · OrientDB · HelixDB |
| Wide-column | Cassandra · ScyllaDB · Amazon Keyspaces · Phoenix |
| Time series | InfluxDB 1/2/3 · IoTDB · GreptimeDB · TDengine · KDB+ |
| Search | Elasticsearch · OpenSearch · Solr · Manticore |
| Vector | Qdrant · Chroma · Pinecone · LanceDB · Faiss · Milvus · Ahnlich · Ahnlich AI · Weaviate · HelixDB |
| Streaming | ksqlDB · Timeplus |

No driver needs vendor libraries for the app to start:

- Oracle uses a pure-Rust client.
- ODBC loads the driver manager only when it is used.
- The ODBC presets do need the vendor's driver installed in order to connect.
- DuckDB is not bundled in the app. The first time you connect, DBine
  downloads the official library, with the version pinned and verified by
  sha256, and the explorer shows the progress ("Downloading DuckDB…"). The
  same happens with the AI assistant's engine. This way the executable weighs
  much less.

## Support the project

DBine is free and will stay that way. If it's useful to you, you can support it
with whatever you like, once or every month, from
[Buy Me a Coffee](https://buymeacoffee.com/addlayer). It is support, not
a license: the app works the same. DBine reminds you about it only after you
have used it on 7 different days, and then once a month.

## Feedback and contributing

- **Bugs and ideas:** open an [issue](https://github.com/addlayer-io/dbine/issues/new/choose)
  (bug, enhancement, driver request or question).
- **Contributing:** pull requests are welcome; how, and what a change needs, is
  in [CONTRIBUTING.md](CONTRIBUTING.md).
- **Security:** report vulnerabilities privately, as [SECURITY.md](SECURITY.md)
  explains; the current security status is public, and
  [docs/security-model.md](docs/security-model.md) says what DBine protects.
- **Roadmap:** what's planned for the next 12 months is in [ROADMAP.md](ROADMAP.md).

## Download

The installers are in
[Releases](https://github.com/addlayer-io/dbine/releases/latest):

- **Windows:** `.msi` or `-setup.exe`, or `DBine_x64-portable.exe` to run
  DBine without installing it (it updates itself too).
- **macOS:** `.dmg`, in Apple Silicon or Intel version, or with Homebrew:
  `brew install --cask addlayer-io/tap/dbine`.
- **Linux:** `.AppImage`, `.deb`, `.rpm` or `.flatpak`
  ([how to install the `.flatpak`](docs/flathub.md#downloadable-flatpak)).
- **Android (phone app):** the `-android.apk`, also at
  [dbine.com/download/android](https://dbine.com/download/android).

The macOS app is signed with an Apple Developer ID and notarized by Apple, and
the Windows installer and app are signed with a code-signing certificate.

## Build

### Requirements

- **Rust** stable and **Node.js** 20 or later.
- A C compiler (Xcode Command Line Tools on macOS, Visual Studio Build Tools
  on Windows, `build-essential` on Linux). llama.cpp and DuckDB are no longer
  compiled: they are downloaded the first time they are used.
- **Linux only:**
  `sudo apt install libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libssl-dev libxdo-dev`.

```bash
npm install --prefix web
cargo install tauri-cli --version "^2"
```

### Development

```bash
cargo tauri dev          # the app with hot reload
cargo test --workspace   # unit tests
```

**macOS: keeping the keychain from asking for permission on every
rebuild.** Development builds are signed "ad hoc" and change identity on every
build, so macOS asks again for each saved password. With a code-signing
certificate named `DBine Dev` in the login keychain (self-signed is enough),
`cargo run` / `cargo tauri dev` sign the app with a fixed identity
(`scripts/dev-sign-run.sh`, configured in `.cargo/config.toml`). After the
first "Always Allow", it doesn't ask again. To create the certificate, once per
machine:

```bash
openssl req -x509 -newkey rsa:2048 -keyout key.pem -out cert.pem -days 3650 -nodes -subj "/CN=DBine Dev" \
  -addext "keyUsage=critical,digitalSignature" -addext "extendedKeyUsage=critical,codeSigning" -addext "basicConstraints=critical,CA:false"
openssl pkcs12 -export -inkey key.pem -in cert.pem -name "DBine Dev" -out dev.p12 -passout pass:dbine-dev
security import dev.p12 -k ~/Library/Keychains/login.keychain-db -P dbine-dev -T /usr/bin/codesign
rm key.pem cert.pem dev.p12
```

Without the certificate, the app still runs, just without a fixed signature.

### Installers

Each system builds its own installers:

| System | Command | Output in `target/<target>/release/bundle/` |
|---|---|---|
| macOS Apple Silicon | `cargo tauri build --target aarch64-apple-darwin` | `.app`, `.dmg` |
| macOS Intel | `cargo tauri build --target x86_64-apple-darwin` | `.app`, `.dmg` |
| Windows | `cargo tauri build --target x86_64-pc-windows-msvc` | `.msi`, `-setup.exe` |
| Linux | `cargo tauri build --target x86_64-unknown-linux-gnu` | `.AppImage`, `.deb`, `.rpm` |

Without `--target`, it builds for the current machine and leaves the files in
`target/release/bundle/`.

### Windows from macOS (the `.exe`, without an installer)

```bash
brew install llvm
cargo install cargo-xwin
rustup target add x86_64-pc-windows-msvc

./scripts/build-windows-from-mac.sh
# → target/x86_64-pc-windows-msvc/release/dbine.exe
```

The script runs
`cargo tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --no-bundle`
with two adjustments to compile the dependencies' C code from the Mac:

- it uses LLVM's `clang-cl`;
- it points cargo-xwin's `lld-link` at rustup's `rust-lld`.

It accepts the Windows SDK license (`XWIN_ACCEPT_LICENSE=1`). The `.msi` and
`.exe` installers are built on Windows or in CI.


### Cloud accounts

For the Google Drive and OneDrive login to work, the registered app's IDs are
compiled in:

```bash
DBINE_GOOGLE_CLIENT_ID=… DBINE_GOOGLE_CLIENT_SECRET=… DBINE_MICROSOFT_CLIENT_ID=… cargo tauri build
```

Locally they can also go in a `.env` at the repo root, which git ignores.

How to register it: [`docs/sync.md`](docs/sync.md).

## Publish a release

`.github/workflows/release.yml` builds the four variants on GitHub Actions:
Windows x64, macOS Apple Silicon, macOS Intel and Linux x64. Then it publishes
the installers in a release.

```bash
git tag v0.2.0
git push origin v0.2.0
```

- The app version is taken from the tag.
- If the secrets `DBINE_GOOGLE_CLIENT_ID`, `DBINE_GOOGLE_CLIENT_SECRET` and
  `DBINE_MICROSOFT_CLIENT_ID` exist, the build includes them.
- **Dry run without publishing:** Actions › release › Run workflow builds
  everything and leaves the installers as artifacts.
- **Before tagging:** run that dry run on `release/<version>`, and run
  `platform-check` by hand (all drivers) too; tag only the sha where both are
  green, and never move a tag. After the security scan or the dry run the
  branch takes only fixes for blockers, and one release owner decides what
  enters. Pull requests that touch drivers or `mobile/` run `platform-check`
  on their own. Details: `.claude/agents/release.md`.
- The installer ships only the SQLite driver. The others are built separately,
  uploaded to the same release, and the app downloads them the first time they
  are used: [`docs/on-demand-drivers.md`](docs/on-demand-drivers.md).

## Repository structure

| Path | What is there |
|---|---|
| `crates/dbine-driver` | The driver contract (`Driver` and `Session` traits) and the helpers |
| `crates/drivers/<engine>` | One crate per engine or protocol family |
| `crates/dbine-drivers` | The driver registry, with one feature per crate |
| `crates/dbine-plugin`, `crates/dbine-plugin-host` | The drivers as separate processes, downloaded on use |
| `crates/dbine-core` | The local state (SQLite), the keychain, export and import |
| `crates/dbine-schema` | Schema conversion between engines and schema comparison |
| `crates/dbine-sync` | Encrypted sync (Google Drive, OneDrive, folder) |
| `crates/dbine-ai` | The AI assistant (built-in model, Ollama, Claude Code, Codex, LM Studio) |
| `src-tauri` | The Tauri commands |
| `web` | The Vue 3 UI |

Documentation:

- [`AGENTS.md`](AGENTS.md): the project's conventions and rules.
- [`docs/drivers.md`](docs/drivers.md): how to add an engine.
- [`docs/on-demand-drivers.md`](docs/on-demand-drivers.md): how drivers are downloaded.
- [`docs/api-commands.md`](docs/api-commands.md): the backend commands.
- [`docs/engine-support.md`](docs/engine-support.md): what each engine
  supports.
- [`docs/explorer-cache.md`](docs/explorer-cache.md): the explorer tree's
  cache.
- [`docs/schemas.md`](docs/schemas.md): creating and dropping schemas.
- [`docs/create-databases.md`](docs/create-databases.md): creating databases with options.
- [`docs/windows.md`](docs/windows.md): the windows, what each one stores and
  closing a window or quitting.
- [`docs/schema-compare.md`](docs/schema-compare.md): how two databases are
  compared and synced.
- [`docs/migration.md`](docs/migration.md) and
  [`docs/schema-conversion.md`](docs/schema-conversion.md): migrating to
  another engine and how types are converted.
- [`docs/vectors.md`](docs/vectors.md): vectors (embeddings) in every engine
  that has them.
- [`docs/ai-assistant.md`](docs/ai-assistant.md),
  [`docs/library.md`](docs/library.md) and
  [`docs/sync.md`](docs/sync.md): the AI assistant, the script library and
  cloud sync.

The integration tests are in `crates/drivers/*/tests/`, marked `#[ignore]`.
They read `DBINE_TEST_<ENGINE>_URL` and run against Docker containers.

## Author

DBine is built and maintained by **Marcos Panichella** at
[AddLayer](https://addlayer.io).

## License

DBine is licensed under the [Apache License 2.0](LICENSE). Anyone who
redistributes it, modified or not, must keep the [NOTICE](NOTICE) file. The
license doesn't grant rights to the names "DBine" and "AddLayer" or their
logos, so a fork has to use its own name; using them to refer to DBine is
welcome, as [TRADEMARKS.md](TRADEMARKS.md) explains. Versions up to and including 1.0.0
were released under the MIT license.
