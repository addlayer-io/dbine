# Changelog

## [Unreleased]

### New

- **An AI agent's work, as a notebook:** Settings › MCP lists the sessions of each MCP client (Claude Code, Cursor, Codex…): its calls with no pause longer than 30 minutes, with the connections it used and how many reads, writes, rejected and failed calls it made. **Open as notebook** turns one into a notebook to continue from: what it explored in one line, each query as a SQL cell on the connection and database it used, and each write as text with its code, so it never runs again. The activity log now keeps each query whole (up to 64 KB), never its rows.
- **Sample databases to try DBine right away:** a new **Sample databases** folder in the explorer holds a store in SQLite (clients, products, orders, invoices and events, with foreign keys, views and a trigger), the same data in DuckDB with a few differences on purpose, and a folder of CSV and Parquet files. A tour notebook crosses them and ends in charts; it opens from the folder's menu or the welcome screen. Nothing is downloaded until you open them, and they need no server. Right-click the folder to open the tour again or to remove them for good.
- **The assistant with your own API key:** besides the built-in model, Ollama, LM Studio, Claude Code and Codex, the assistant works with your own key for OpenAI, Anthropic, Azure OpenAI, Google Gemini, xAI Grok or any OpenAI-compatible server (OpenRouter, Mistral, DeepSeek, a company gateway…). Paste the key in the assistant's settings, test it and pick a model from the list or type it (an Azure deployment). The provider bills your account; DBine charges nothing. The key stays encrypted on this computer and never travels with the cloud backup, and, as with the other remote models, data rows are never sent.
- **Qdrant, the vector database:** connect to a Qdrant server or Qdrant Cloud with its API key. Collections and their aliases appear in the explorer, each point is a row with its id, its payload fields and one column per vector (dense, sparse or several per point), and the console takes Qdrant's own requests, such as `POST /collections/<collection>/points/query` for a similarity search. It also has the collection designer, editing in the grid, transfers to and from any engine, migrations that turn another engine's tables into collections and back (a pgvector table keeps its vectors, their HNSW indexes and its key as the point id; coming back, a sparse vector column takes the dimension of the highest index in the data, so every row can be compared by distance), data and schema compare, snapshots as backups, the Monitor, health checks, the optimizer as a server job and the slow-request profiler.
- **Chroma:** connect to a Chroma server or Chroma Cloud with its token. The databases of the tenant appear in the explorer with their collections, each record is a row with its id, its document, its metadata and its embedding, and the console takes Chroma's own requests, such as `POST /collections/<collection>/query` for a similarity search. It also has the collection designer, editing in the grid, filters on metadata and documents, transfers to and from any engine, migrations from and into other engines, data and schema compare, the Monitor, health checks and renaming collections. On Chroma's own server, DBine's drops avoid a server bug that would leave a dropped collection's list metadata in other collections.
- **Pinecone:** connect to Pinecone with its API key. Namespaces appear as databases and indexes as their tables, each record is a row with its id, its metadata and its vectors, and the console takes Pinecone's own requests, such as `POST /indexes/<index>/query` for a similarity search, sent to the index's own host. It works with vector indexes and with the new document indexes, and can convert one into the other. It also has the index designer, editing in the grid, transfers to and from any engine, migrations from and into other engines, data and schema compare, backups and collections, backup schedules, imports and conversions as jobs, the Monitor and health checks.
- **LanceDB:** open a LanceDB folder on your computer (choose it with the new folder picker), a bucket (`s3://`, `gs://`, `az://`) or LanceDB Cloud. Its namespaces appear as databases, and the console takes LanceDB's SQL, with vector search written as `ORDER BY distance(embedding, [ … ]) LIMIT 10` and full-text search with `fts()`. It also has the table designer, editing in the grid, transfers to and from any engine, migrations from and into other engines, data and schema compare, table versions and tags as backups, optimize, compaction and index rebuilds as jobs, and health checks. The assistant and MCP read it without asking, because DBine runs those reads where writing is impossible. The driver downloads the first time you open a LanceDB connection.
- **Milvus:** connect to a Milvus server or Zilliz Cloud with a user and password or a token. Databases, collections, aliases and partitions appear in the explorer, each entity is a row with its fields and its vectors (float, float16, bfloat16, int8, binary and sparse), and the console takes Milvus's own REST requests, such as `POST /v2/vectordb/entities/search` for a similarity search. It also has the collection designer with every index and metric Milvus accepts for each vector type, editing in the grid, transfers to and from any engine, migrations from and into other engines, data and schema compare, users, roles and privileges, health checks with fixes, loads, compactions, flushes, index builds and imports as jobs, and snapshots as backups on Milvus 3.0. With the management port (9091) set, the Monitor adds the server's metrics and the profiler its slow-query log.
- **Ahnlich:** connect to an Ahnlich vector store and to its AI proxy. Stores appear in the explorer, and the console takes Ahnlich's own commands, such as `GETSIMN` for a similarity search. In the database, each entry's vector is its key, and the grid edits and compares entries by it. Through the AI proxy, entries are texts or images that the store's model turns into vectors, so you search by meaning. Both have the store designer, editing in the grid, transfers to and from any engine, migrations from and into other engines, data and schema compare, the Monitor and health checks.
- **Weaviate:** connect to a Weaviate server or Weaviate Cloud with its API key. Collections, their tenants and aliases appear in the explorer, each object is a row with its properties and its vectors, and the console takes Weaviate's own requests: `SEARCH` and `AGGREGATE` with the gRPC request in JSON, which also work on Weaviate Cloud clusters without GraphQL, GraphQL queries where the server still has them, and REST requests. The editor highlights and completes all three. It also has the collection designer, editing in the grid, transfers to and from any engine, migrations from and into other engines, data and schema compare, backups, users, roles and permissions, cross-references as foreign keys, the Monitor and health checks. The assistant and MCP run searches that don't call a model without asking.
- **HelixDB, the graph-vector database:** connect to a HelixDB server (HelixDB 2 API). Labels and edges appear in the explorer, with their vector properties and the indexes on them, and the console takes native queries (the operation trees sent to `POST /v2/query`), Cypher and SQL. It also has the designer, editing in the grid, transfers to and from any engine, migrations from and into other engines, data and schema compare, the Monitor, health checks, plans and dependencies. The assistant and MCP run native read batches without asking, because the server enforces them as reads.

### Improvements

- **A quieter first launch:** the first thing DBine offers is to import the connections of the other database tools on the computer, when it finds any, and the notice about usage data comes after it. The reminder to support the project no longer appears the first time; it waits until DBine has been used on 7 different days, then appears once a month.
- **Hidden tabs free their memory sooner:** a query editor you haven't looked at for 5 minutes, instead of 30, frees its results from memory, and brings them back from the encrypted copy on your computer when you open its tab again, without running anything ([#216](https://github.com/addlayer-io/dbine/issues/216)).
- **Code quality for the vector databases:** the editor now flags risky requests in Qdrant, Chroma, Milvus, Pinecone, Weaviate, Ahnlich and LanceDB: a delete or update whose filter matches everything, dropping a whole collection, index, store or table, a full read without a limit, a LanceDB vector search without `LIMIT`, and the Weaviate searches that call a model your provider bills.
- **Graph databases as migration sources:** the node labels and the relationship or edge types of HelixDB, Neo4j, Memgraph and Amazon Neptune migrate as tables. `$id` is the key, and edges and relationships carry `$from` and `$to`. Between HelixDB labels, edges keep their foreign keys. Update the Neo4j driver.

### Fixes

- **Function descriptions on MariaDB 11.8.10 and later:** the editor's suggestions for built-in functions came without a description on these versions, whose help tables no longer include each function's syntax. They show the server's description again, with the arguments DBine knows. Update the MySQL driver.
- **A notebook exported to Python reaches the same server:** for an Elasticsearch, OpenSearch, Solr or InfluxDB connection whose host is a URL without a port, the exported code now uses the connection's port, as DBine does, instead of the URL's default one.
- **Migrations from MongoDB, Cosmos DB, CouchDB and Couchbase:** a migration whose source is one of these found no table to copy, because their tables are collections. Their collections are offered now, like any table.
- **The migration screen lists collections and labels:** its table picker offered only tables. It now also lists collections and labels, so a migration from MongoDB, Qdrant and other collection engines can be set up from the screen.
- **Migrations into DynamoDB:** a new table no longer fails its copy with "missing column in the target", which happened because a new DynamoDB table only describes its key until it has rows.
- **Security, PostgreSQL:** in a database where another user created functions or operators named like PostgreSQL's own, the protection DBine applies to its own work stopped partway through a notebook cell that writes rows, so writing in Update or Upsert mode could still run that user's code with your permissions. It now holds for the whole write, including its transaction. Update the PostgreSQL driver.
- **Security, rename:** code put back after a rename is now also left for review when its comments read differently depending on whether the server nests them, and, where it is dropped and created again (as on CockroachDB), when it runs with its owner's rights (`SECURITY DEFINER`) without naming that owner, since created again it would run as you. The renamed object's own definition, where the engine writes it again to rename it (SQL Server and Babelfish modules, views on some engines), is checked the same way; when it doesn't pass, the script is refused and the object is renamed by hand.
- **Nested comments on Db2:** Db2 reads a `/* … */` inside another one as nested, and DBine now reads it the same way on Db2 for LUW, IBM i and z/OS. A query with a nested comment, such as `SELECT 1 /* a /* b */ c */ FROM SYSIBM.SYSDUMMY1`, no longer fails, and a statement commented out inside one, such as `/* old /* note */ DROP TABLE t; */`, no longer runs. The editor's parameters and name lookups also read nested comments as the server does, on Db2, PostgreSQL, SQL Server, Sybase and ClickHouse. Update the ODBC driver.

## [1.7.2] - 2026-11-28

### Improvements

- **FLOAT16 and BFLOAT16 vectors on Valkey:** the key designer offers FLOAT16 and BFLOAT16 vector fields for a Valkey search index, as well as FLOAT32 (valkey-search 1.3 or later). On an older valkey-search, the server's refusal comes with the version that brings them.
- **Less memory with many tabs open:** a query editor you haven't looked at for 30 minutes now frees its results from memory, and brings them back when you open its tab, from the encrypted copy on your computer and without running anything again. Sort, scroll, columns, selection and chart stay as you left them, and the editor keeps its text and undo history. Tabs running a query or with unapplied edits are never paused, and neither is any result that couldn't be saved, for example with "Keep results when closing DBine" turned off ([#216](https://github.com/addlayer-io/dbine/issues/216)).
- **Sort the Monitor's tables by any column:** sessions, running queries, waits, databases, objects and every other table in the Monitor sort with a click on a header (one way, the other, then back to the order the server sent). Sizes and times such as "800 MB" and "1.5 GB" sort by what they measure, and the sort stays while the Monitor refreshes. It sorts the rows on screen, so in a list that shows only the top entries it reorders those.

### Fixes

- **Elasticsearch 8 without security:** the Security tab of an Elasticsearch 8 server with security turned off (`xpack.security.enabled=false`) showed the server's raw "Incorrect HTTP method" error; it now says that security is turned off on that server.
- **Security, Neo4j:** node labels, relationship types, property names and index definitions that contain unusual characters are now always read as names, in the queries DBine writes and in the scripts it shows. The lineage prepared after connecting no longer queries each label and relationship type, catalog reads use read access mode, and the read-only check reads a statement the way Neo4j does. Update the Neo4j driver.
- **Security, PostgreSQL:** on a server where another database user had created functions or operators named like PostgreSQL's own, reading its objects (opening a database in the explorer, columns and definitions, lineage, the Monitor, search and more) could run that user's code with your permissions. Before these reads, and before reading data to copy it, comparing data, cloning, the profiler and DBine's actions on databases and jobs (never your own statements), it now looks for such look-alikes; where it finds them, it works using only the server's own functions and operators, shows types and definitions with their schema, and the Monitor names what it found so you can check who created it. Where there are none, nothing changes. Applies to PostgreSQL, Timescale, AlloyDB, Cloud SQL, Aurora, EDB, Fujitsu, YugabyteDB, Greenplum, Cloudberry, Greengage, KingbaseES and openGauss. The check comes before the work: a look-alike created after it, while that work is still going on, isn't caught. In a database where they exist, a job run from DBine or a trigger fired by a copy that names objects without their schema can fail. Update the PostgreSQL driver.
- **Security, rename:** after renaming an object, code that belongs to a schema is rewritten into the script only when its own text names that schema and the object; otherwise it is listed among what the rename affects, to review by hand, because run as written it could create or replace an object in your schema with another user's code. It is also left for review when its text has line breaks or characters the server may read differently, or says it runs as whoever creates it (`EXECUTE AS SELF`), and what would be dropped and re-created along with an object follows the same rules. On Oracle and SAP HANA, code of another schema than the renamed object's is always left for you to review.
- **Queries on an opened file are no longer lost:** opening a database or data file (File › Open, double-click, drag and drop or the command line) makes a temporary connection, and the next start removed it together with its saved queries. DBine now saves that connection as soon as you write, edit or rename a query on it, and says so. Opening a file only to look at it still leaves nothing behind. Queries you had edited on a file that is still open when you update are kept too ([#227](https://github.com/addlayer-io/dbine/issues/227)).
- **A renamed query keeps its new name:** renaming a query from the explorer while it was open in a tab was undone by the next thing typed there, because the tab saved the old name again ([#229](https://github.com/addlayer-io/dbine/issues/229)).
- **"No sort" restores the original order:** after sorting a query's results by a column, the third click on its header now puts the rows back in the order they arrived.
- **Saved results aren't dropped for space that's already free:** saving a result again when the saved results were close to their size limit could delete older ones that still fit.
- **SQL Server older than 2022:** the Monitor showed "'CURRENT_TIMEZONE' is not a recognized built-in function name" and no time zone. It now shows the server's UTC offset on those versions, and the zone's name on newer ones, as before.

## [1.7.1] - 2026-11-25

### New

- **Analizar con IA on a failed query:** next to a query's error, a button asks your AI (the one chosen in the assistant) why it failed. It sends only the SQL that ran, the error and the structure of the database, never rows, and only when you click. You see the model, the seconds and a Cancel button while it works, and the explanation streams in where the provider allows it. The corrected query appears in the editor as a proposal, with removed text in red and added text in green, and Accept and Reject on each change and for all of them. The text does not change until you accept, one Undo reverts it, and nothing is run. Connections of a company that does not allow the AI keep refusing it.
- **Lineage across connections:** the lineage follows a source outside the database into the connection that holds it. A Power BI table that reads a SQL Server, Databricks, PostgreSQL or other table shows that source as a grey card. One click finds the saved connection it points to (or asks once, or offers to **create the connection from the source** with the server and database already filled in), and the card becomes the real table, with what it uses, level by level. The other way round, **Include other connections** shows which Power BI tables read an object, and from there the semantic model and the reports and dashboards that read it, with the connection of each card marked. In DBine Enterprise the company's server resolves the sources to the connections each person may use, and **Include other connections** also works from an Enterprise connection.
- **Following a lineage needs no connection in the explorer:** clicking a source card that has one connection goes there at once. With none, the panel asks for a user and password right there (read-only, with **Remember on this computer** to keep the password in the system keychain) and the lineage connects by itself, without adding anything to the sidebar. **Settings › Lineage sources** lists those connections so you can forget them (with their remembered password) or **add them to the explorer** as regular connections.
- **Filter the lineage by type:** the lineage of a database or Power BI model has a **Types** list with a checkbox and a count for each type: tables, views, measures, procedures and the rest of the database's objects, and, each on its own, jobs (the server's and Databricks'), notebooks, pipelines, queries, reports, dashboards, files and other sources. Unchecking a type hides its cards and their lines.

### Improvements

- **Faster "View dependencies…":** on PostgreSQL, Oracle, SAP HANA, MySQL, MariaDB, ClickHouse, Db2, Firebird and Power BI, what depends on a table, view, routine, sequence or column is read from the engine's own dependency catalog, filtered by that object, instead of reading the definition of every view, routine and trigger of the database one by one. The wait no longer grows with the number of routines. Code the catalog cannot see (dynamic SQL, procedural bodies) is read only when its text holds the name. In Power BI only the dependency rows that reference the object are asked for. If the server refuses the catalog, DBine reads the definitions as before and says so.
- **Dependencies and lineage read less of the server:** the references of a table with no foreign keys no longer read the structure of the whole database to say so, and the lineage of a database with scheduled jobs lists the server's databases once instead of once per job.
- **A huge Power BI model's lineage fills in as it is read:** instead of one long wait that ended in an error, the lineage of a model is read in short steps: tables and sources, relationships, the dependencies of measures and columns in batches, then the reports and dashboards. The diagram appears with the first step and is drawn again as each step ends, with a progress label and a "Partial lineage" notice until everything is there. What was read is saved after every step, so the next opening continues where it stopped. A step that fails is retried once, then marked with a button to read just that step again while the rest goes on.
- **The lineage opens already resolved:** DBine keeps the lineage of each database (and, for Power BI, the sources of each model) next to the explorer's cache and, once connected, reads it in the background, one database at a time. The first time you open it there is nothing to wait for. Opening the lineage shows the saved one at once, with how long ago it was read, and refreshes it behind the scenes. **Settings › General** has a switch to turn the precalculation off and a button to clear the saved lineage.
- **Faster lineage search over large Power BI tenants:** the search for who reads an object across Power BI models reads only each model's sources, with a time limit, and the number of models read at once is a **Setting** (1 to 16, 4 by default). If you are a Power BI administrator, DBine also asks Power BI's admin scanner API where every model reads from and opens only the models that can read the connection you are searching from. If it isn't available for your user, the models are read one by one, with a note.
- **Power BI's admin API is asked for on request, never with the sign-in:** the scanner needs an extra read-only permission that only an administrator can approve, so it is no longer part of the sign-in and nobody is blocked by it. DBine uses it silently when your account already has it. Otherwise the search reads the models one by one and says what is needed. In **Settings › General**, a switch turns it off, and **Authorize the admin API…** (one per Power BI connection) asks for the permission once in the browser. If you are not an administrator, you get Entra's refusal as a plain message.
- **The wait when opening a lineage is a setting:** opening the lineage, dependents or references of a very large model or database no longer gives up at 5 minutes. The limit is 15 minutes by default, and **Settings** lets you raise it. The wait per Power BI model (3 minutes by default) and the length of a search (15 minutes) can be raised the same way.
- **Links in the lineage open in the browser:** the web addresses in the lineage's detail panel (a Databricks job, notebook, pipeline, query or dashboard, a Power BI report) are links now, and a click opens them in the browser. A Databricks job or notebook that DBine can't connect to shows its page's link too.

### Fixes

- **DBine Enterprise: "Ver datos" and the connection no longer hang in "Conectando…":** opening a table's data on a company connection could freeze that connection's channel to DBine Bastion, so every later action on it (connecting, listing databases, running a query) waited for ever. The channel now keeps answering. A connect that Bastion doesn't answer in 30 seconds fails with a message, and the next try opens a new channel. The explorer also no longer forgets every minute that a company connection is connected, nor hides its loaded databases and tables behind "Conectando…" while it connects again.
- **DBine Enterprise: when the company ends your access, nothing of it stays:** if your access is revoked, DBine disconnects from the company, closes its sessions and deletes the local data tied to it (connections, saved queries, history, explorer cache, lineage, results and the AI conversations that used it), and tells you why. It happens at once on a revocation, on a refused sign-in, when another person signs in on the computer, and after 24 hours without being able to verify your access.
- **DBine Enterprise: losing part of your access removes only that part:** if the company takes away a database, a connection or a group's access but you keep the rest, DBine closes the sessions on what you lost and deletes only its local data about it (explorer cache, lineage, saved queries, history, tabs and the AI conversations about it), leaving your other connections and databases untouched. It happens within seconds, and the next sync corrects it if DBine missed the notice. Losing your whole access still deletes everything.
- **DBine Enterprise is back in the explorer:** the **Enterprise** button and its sign-in are shown in every build again.
- **The lineage of a Power BI model honors the wait you set:** reading it in chunks gave up at 90 s whatever **Settings** said (the screen showed 15 minutes but the app used 90 s, and never more than 3 minutes). Each read now waits the time in Settings, 15 minutes by default.
- **Opening a lineage no longer waits for another read of the same database:** opening the lineage of a database or Power BI model while DBine was reading it in the background (or while a schema compare or a search across models read it) waited for that read to end, and could fail with "the connection is still busy reading the structure". Long reads of the same database now run side by side, up to three at once, and the dependencies of a large Power BI model are read three batches at a time.
- **Searching Power BI no longer stops at 200 models:** the lineage search and the background warm-up read every model of the workspace.
- **Oracle: renaming with impact no longer lists the object as its own dependent:** when the object came from the session's own schema, Oracle's dependents list (including the impact list of a rename) showed the object itself as one of its dependents. It no longer does.
- **A failed SQL format no longer covers the editor:** when the formatter could not parse the query, its message listed every token it expected and filled the window with no way to close it. Now the message shows only where it failed and what it did not expect, fits in the window, and has a close button. Your SQL stays untouched.
- **Following a lineage source is safer:** a connection DBine creates from a source in a lineage now uses verified TLS, like any new connection, instead of an unencrypted or unchecked one while you type a password. Sources that are files or paths (Access, dBase, SQLite, DuckDB, ODBC, network shares) or an engine DBine does not know are no longer opened from a lineage: add them by hand and confirm them yourself.
- **Two web libraries updated to their patched versions:** the libraries DBine uses to read web addresses and cookies were updated to fix two low-impact security advisories.

## [1.7.0] - 2026-11-21

### New

- **Vectors (embeddings):** DBine reads, edits, indexes, compares, moves and searches vectors on the engines that store them, such as PostgreSQL with pgvector, MySQL, Oracle, SQL Server, Snowflake, Elasticsearch, OpenSearch, Redis and its relatives, MongoDB, Cassandra, DuckDB, libSQL and Neo4j. A vector cell shows its first numbers and a badge with its dimensions, and the cell viewer gives its element type, norm, minimum and maximum. Edits are checked against the column's dimensions and element range before they reach the server. Each engine keeps its own types, index algorithms and distances.
- **Vector indexes in the designer and the explorer:** the table designer creates and edits vector indexes (HNSW, IVFFlat, DiskANN and the others each engine offers) with their distance and settings, and the explorer lists them in the Indexes tab. Redis, Valkey and Dragonfly list their search indexes in a folder of their own in a key database, with their fields and templates in the menu, and can drop them.
- **Vectors in compare, transfers and conversion:** schema compare and sync, data compare, transfers, clones, migrations, subsets, test data, masking and schema conversion carry vectors and their indexes between engines. When the target can't hold something exactly, the conversion report says what changed or was left out, and why: for example a Hamming index on binary vectors kept as cosine in libSQL, or a flat index too wide for Cosmos DB becoming a quantized one.
- **Vectors in notebooks, export, database docs and the assistant:** DataFrame SQL, exports, the database documentation and the AI assistant and MCP tools know about vector columns and indexes. The editor completes the vector functions and operators of each engine.
- **The explorer's filter finds what isn't open, also inside code:** as you type, the filter looks for the text in the open databases, first in what the explorer remembers from last time (at once) and then on the server by name, and shows each match in its folder (Tables, Views…) without opening them by hand. With **</>** on, it also looks inside definitions: views, procedures, functions, triggers, and Power BI's measures and tables (their Power Query and DAX). Those matches are tagged **code**, with the line where the text is. **Search in database** on Power BI now also searches the tables' Power Query and calculated columns. BigQuery bills each metadata query, so there the filter asks the server only when you press **Enter**.
- **Lineage, and what an object uses:** **View dependencies…** now also lists what the object itself uses: the tables and views a view reads, the routines a procedure calls, the tables its foreign keys point at, and sources outside the database. **View lineage…** draws both directions as a diagram, with what it uses on the left and what uses it on the right, and each card opens one more level either way. Solid lines come from the engine's catalog, dashed ones from reading the code, and a click shows the lines that name the other object. Each engine reads its own dependency catalog where it has one: SQL Server, Oracle, PostgreSQL and its family, MySQL 8, Db2, SAP HANA, Firebird, ClickHouse, Snowflake, MongoDB views and Cassandra. Databricks uses Unity Catalog's lineage, and Power BI uses `INFO.CALCDEPENDENCY` and the sources of each table's Power Query. Linked servers, database links, foreign tables, other databases and Power BI's data sources show as sources outside the database. The server's jobs are part of it too: the SQL Server Agent jobs, pg_cron and pgAgent jobs, `DBMS_SCHEDULER` jobs, MySQL events and the other scheduled jobs whose steps run an object show to its right, so the lineage runs from a table through the views and procedures that use it to the job that runs them. A job's own lineage, from **Scheduled › On the servers**, shows what its steps use.
- **Lineage of a whole database:** right click on a database, a schema, a folder (Tables, Views…) or a Power BI model › **View lineage…** draws every object and every dependency of it, with the sources outside the database and the server's jobs, in one diagram. Above about 200 objects it opens as an overview with one card per schema, and a double click opens one; it can be filtered by kind and text, to the confirmed lines only, and to the objects that have dependencies. The relations (foreign keys, and a Power BI model's relationships) run in parallel to the lineage, so a switch shows them along with it or leaves the lineage alone; in the whole-database view they start hidden. SQL Server, PostgreSQL and the engines that share its catalog, Oracle, Db2, SAP HANA, MySQL and MariaDB, ClickHouse, Snowflake, Databricks, MongoDB views and Power BI's whole model read it from their own catalogs and load it when the tab opens; the other engines show what the scan does and an **Analyze** button, because it reads every definition.
- **Search in results:** ⌘F (Ctrl+F) in a result's grid, or the magnifier on the results bar, searches every loaded row and column, not just the ones on screen, and highlights the matches. It lists the columns with matches and how many each has (a click limits the search to one), goes from match to match with Enter, marks where the matching rows are beside the scroll bar, and can leave only the rows or the columns with matches. Large results are searched in the background, so the window keeps responding. With only the matching rows showing, copying and exporting offer just those rows.

### Improvements

- **Schema conversion uses what the target really has:** migrations, schema compare, scripts for another engine, subsets and notebook tables now convert with the foreign keys, indexes, comments and vector indexes the target engine can hold. What it can't hold is left out and the report says so, instead of the script failing on it.
- **Neo4j reads from MCP clients and the AI assistant are enforced by the server:** they run in Neo4j's read access mode, so a read that calls Neo4j's own vector functions or searches a vector index runs at once, and a write is refused by the server itself.
- **Snowflake integer vectors:** `VECTOR(INT, n)` is read, edited, compared and converted as a vector of whole numbers, which keeps them exact on the way to other engines.
- **Redis, Valkey and Dragonfly search indexes compare equal:** an index is read without the settings each server reports at their defaults, so the same index no longer shows as different on each after a sync.
- **DuckDB opens files with HNSW indexes without downloading anything:** the vss extension is loaded only if it is already installed, and DBine downloads it only when a write needs it.
- **Mark every column as key at once in Compare data:** in **Queries** mode, the box in the **Key** header of the column table marks every paired column as part of the key, or clears them all, instead of one by one. It shows a dash while only some are marked.
- **Databricks explorer without waiting for the SQL warehouse:** connecting to Databricks and opening catalogs used to wait for a stopped SQL warehouse to start, which can take minutes, and a big catalog's tables were read through `information_schema`. The explorer now gets catalogs, schemas, tables, views and functions from Unity Catalog, which needs no warehouse and answers in a few calls. Connecting still checks your sign-in and your access to the warehouse, and starts it if it's stopped, but no longer waits for it: a query waits for it as before. The legacy `hive_metastore` and foreign catalogs are still read with SQL.
- **The explorer opens at once and keeps up with changes made elsewhere:** while a connection opens, the explorer shows its databases and objects as they were last time, and the server's answer replaces them. If the connection fails, its error shows instead. What's open is read again in the background after five minutes, when you come back to DBine, and right after a `CREATE`, `ALTER`, `DROP` or rename run in the editor, so objects created or changed outside DBine show up without **Refresh**.
- **The explorer shows big databases folder by folder:** a database shows its schemas, and each folder (Tables, Views…) shows its own objects when you open it, 1,000 at a time with **Load more**, instead of the whole database at once. Completion looks up names as you type them and the tables a query names, the explorer's filter finds objects in folders that aren't open, and the table pickers of Compare data and the query builder search as you type. On almost every engine each folder, search and jump asks the server only for its own objects, a page at a time: with 50,000 views in a SQL Server database, its tables open in about 10 ms. Power BI, Athena, Solr, Neptune, ksqlDB, Manticore, Databend and Flight SQL servers other than DuckDB read their list once and page it in DBine.
- **Each column's data type in the results grid:** the grid header shows the type of every column in small text under its name. A switch in Settings › General hides it.
- **New notebook from the explorer:** right-click a connection, a database or a schema and choose **New notebook**, next to **New query**. The notebook opens with its cells already set to run there.

### Fixes

- **A source's names could add commands to a migration script:** when a table went to MongoDB, Solr or Couchbase, the notes DBine writes about a vector index or field it had to adapt carried the source's name unchanged. Some engines, such as PostgreSQL, allow a line break inside a quoted name. A name with one could end the note and add a command, such as dropping a database, that then ran on the target with your permissions. Names in those notes are now written so they can't.
- **Oracle vectors that claimed millions of dimensions:** copying or pasting a sparse vector whose text claimed more dimensions than Oracle allows (65,535) into a dense VECTOR column could make DBine run out of memory. Such text is no longer read as a vector.
- **View dependencies… on SQL Server without db_owner:** a login that may not read `sys.sql_expression_dependencies` got an error. It now gets the objects whose code names the table or view, found by reading their definitions, and the tab says which permission would confirm them.
- **OceanBase sequences missing from the explorer:** on OceanBase 4.4 a database's sequences didn't show. The catalog view DBine read names the database only by its id. They are now read by owner.
- **Compare data out of memory on wide queries:** comparing two queries with many columns, such as 60 columns over millions of rows, could stop with DuckDB's "Out of Memory Error: failed to pin block". Without a number tolerance or **NULL equals blank**, each row now goes to DuckDB as a hash of its values as compared, as a table compare does, and the compare fits its memory. With a tolerance or **NULL equals blank**, DuckDB works on one thread with more memory for wide results.
- **Compare data out of memory with repeated keys:** comparing two big queries whose key repeats on a few rows, such as one month of a Databricks table against two, could stop with DuckDB's "Out of Memory Error: failed to allocate data of size 16.0 MiB" at about 4,000,000 rows. Keeping each key's first row made DuckDB hold every row whole in memory while it brought the differences back; the repeated rows are now found by the key alone. DuckDB also gets one thread per 64 MB of the memory it may use, at most, so the compare fits on machines with many cores.
- **SQL Server numbers as text in DataFrame SQL:** a notebook cell over an earlier SQL Server result loaded its nullable numeric, decimal, money, bit, date and time columns as text. A `SUM` over them failed, and comparisons and sorting went by text. They now load with their types.
- **Compare data guessing a key of almost every column:** in **Queries** mode, a query over one table without an id-like column got every column but its decimals as the key, so the compare could only find missing rows, never changed ones. The key now comes from that table's primary key or a unique index. A query that groups still gets its descriptive columns. With no clear hint nothing is marked and DBine asks for the key. A line under the column table says where the key came from.
- **Compare data in query mode cut off at the bottom:** with many columns, the column table of **Queries** mode pushed the number tolerances, **Include equal rows** and **Compare** below the window, and nothing scrolled to reach them. The column table now scrolls on its own, with its header in view, and the top of the tab scrolls when the window is short.
- **Explorer stuck on "Loading…" behind other work:** opening a database or a table in the explorer waited for whatever else was reading that database's structure: the editor's autocompletion, a schema compare, a migration or a dependencies scan. It could fail after 60 s saying the connection was busy. The explorer now reads on its own, and so do long reads, so neither waits for the other.
- **Big Databricks tables in Compare data, export and copy:** comparing, copying or exporting a big Databricks table stopped with "Databricks truncó el resultado… (25 MiB)… no se copia una tabla incompleta", which named the wrong limit and spoke of a copy even in a comparison. Databricks hands one read at most 100 GiB, measured in its internal format, which is often several times what the table takes up on disk. Big tables are now read in parts, every part of a Delta table at the same version, and a part Databricks still cuts is read again in smaller ones, so an incomplete read is never used. When Databricks refuses to deliver a table through external links, the error now gives its reason, even if the refusal comes after the query was sent.
- **Connection forms partly in Spanish:** some texts that drivers show stayed in Spanish whatever the interface language. Among them were Power BI's sign-in application and query API options, SQL Server's and Azure SQL's Microsoft Entra ID sign-in modes, the ODBC driver field and its help, Neo4j's encryption help, the examples in several fields, and some items of the explorer's create menu. They now appear in every language DBine offers.
- **Couchbase 8.0 grants and functions:** the grants list shows the query roles by the names GRANT uses (`query_select`, `query_insert`, `query_update`, `query_delete`) instead of the short names Couchbase Server 8.0 reports. A script that creates a function, scope or collection waits until the server lists it, so the explorer shows it right after and a collection made in a new scope no longer fails with "Scope not found". After a failed statement the script stops waiting.
- **Valkey search indexes past 10,000 vectors:** browsing or copying an index with no numeric field no longer fails when more than 10,000 documents are asked, valkey-search's limit. A subset that this limit leaves incomplete says so in the plan and in the report.
- **Redis uncompressed SVS-VAMANA indexes:** the script for an uncompressed index no longer writes a compression setting that Redis refuses.
- **libSQL 1-bit vectors:** they are read as 0 and 1, the form bit vectors have everywhere else in DBine, instead of 1 and -1, which another engine's bit column took as all ones. A clone, script export, migration or compare of a table with a hand-made L2 index on 1-bit vectors no longer fails; a warning says that such an index ranks wrong.
- **openGauss tables failing to read or copy:** reading or copying a table could fail with a message that the COPY ended without its end mark. openGauss ends its binary COPY without it, and DBine now accepts that.
- **MongoDB 7 without search indexes:** a server without mongot, which refuses the search index listing, is treated as having no search indexes, and a listing that fails says why.
- **Cassandra and ScyllaDB JSON columns:** a JSON value from another engine, such as an object or array from PostgreSQL's jsonb, is written as its JSON text in a text column.
- **DuckDB HNSW indexes:** the distance of an index DuckDB 1.5 lists without its settings is read from the extension, so a cosine index no longer reads as euclidean, and schema compare tells HNSW indexes apart by their settings.
- **OceanBase events in the scheduler designer:** saving an event with a composite interval such as `'1:30' HOUR_MINUTE`, or with `WEEK` or `QUARTER`, failed with a syntax error, because OceanBase's `EVERY` takes only SECOND, MINUTE, HOUR, DAY, MONTH and YEAR. The form now offers only those on OceanBase (90 MINUTE does what 1:30 HOUR_MINUTE did). The "disabled on the replicas" status doesn't exist in OceanBase and is no longer offered there.
- **OceanBase events with a `BEGIN … END` body:** an event couldn't be saved again after reopening it, because OceanBase stores the block without `BEGIN` and `END` and the form showed loose statements it refused. The form shows it as a block again. OceanBase keeps each event's own SQL mode whatever the session's, so the SQL mode field is read-only there and the form's note says so; before, a mode typed in the form was silently not kept.
- **OceanBase roles in Users and permissions:** a role created with `CREATE ROLE` was listed as a locked user. OceanBase leaves a role's password-expired flag empty, unlike MySQL; roles are now listed as roles.
- **IBM Db2 on macOS lost data and showed NULLs as junk:** IBM's driver for macOS reports lengths in a size DBine didn't expect. NULL values read as long runs of NUL characters, which hit NULL cells, column defaults and comments in the table description and the scripts built from them. Loading several rows at once into Db2 (transfers, copies, test data) stored truncated or empty strings without any error, and multi-row transfer reads failed. DBine now detects such a driver when it connects: NULLs are NULL and every row loads complete. Transfers through that driver read and load one row at a time, so they are slower.
- **Db2 scheduler: editing a task whose start had passed:** **Scheduled › On the servers** refused every edit of a Db2 (LUW and z/OS) task whose start time was already in the past, saying the start had passed, and saving a task unchanged counted as a change. Db2 keeps the start to the microsecond and the form shows seconds; they are now compared to the second.

## [1.6.3] - 2026-11-18

### Improvements

- **Anonymous usage data counts each day of use:** when DBine stays open from one day to the next, the first click or key of the new day counts like opening it, and the first launch after installing is marked as such. Nothing else is sent: still no identifier of you, the computer or the installation, and **Settings › General** turns it off as before. What's sent is listed in the telemetry documentation.
- **Export what Compare data found:** **Export…**, next to the lists, saves the list on screen to CSV, Excel, JSON, SQL, XML or the other result export formats. That can be the different rows, the rows only on one side, or the equal ones. Every row that passes the list's filters is exported, in its order, not only the rows on screen. A different row puts each column's left and right values side by side, with a last column naming the ones that differ.

### Fixes

- **Arrow keys leaving the results grid's view behind:** moving the selected cell with the arrow keys past the right or left edge of a results grid kept the view where it was, so the selection went off-screen; Tab and Enter while editing a cell did the same. The grid now scrolls to follow the cell, sideways as well as up and down.
- **Exporting a "Run on several databases" result wrote only the rows on screen:** the grid keeps the editor's maximum rows per database, and **Export** saved only those, not the whole result. Exporting it now runs the query again on each database, one after the other and read-only, and writes every row to the file, with the `base` column first for the merged grid. A database that fails stops the export and is named, and no half-written file is left.
- **SQL Server explorer waiting on another session's changes:** opening a database's tables, procedures or other objects could stop for 60 s and fail, saying the server didn't respond, while another session, such as an ETL or a deployment script, had a transaction open that created or altered objects. The explorer now reads them right away, along with their columns and definitions and the schema that completion uses. Only the source of the very object that transaction is altering still waits.
- **Mail from scheduled tasks, security:** the library that sends mail is updated past six advisories in its SMTP code. A server, or someone between DBine and it, could forge the server's replies around STARTTLS; a line ending in a lone line break could slip SMTP commands into the conversation; an address with a quoted part could reach a different recipient; and a malformed reply could stop the send or fill memory. This covers the **Send an email** step and **Settings › Mail**.

## [1.6.2] - 2026-11-16

### Improvements

- **See the equal rows in Compare data:** **Include equal rows**, next to **Compare**, lists the rows that are the same on both sides, not only their count. The count becomes a list next to the differences, in key order, that you can sort and filter like them, for tables and for queries. Up to 100,000 rows are listed; the count stays exact past that.
- **Compare only some rows of two tables:** **Switch to queries** turns a table compare into a compare of two queries, with each side's query that reads its whole table already written, on any engine, and the same key. Add a `WHERE` on either side and compare again to look at only those rows.

### Fixes

- **Query parameters you don't want to type again:** **Query parameters** now has **Don't ask again in this tab: use these values**, so the tab's next runs fill them in without asking. **Edit parameters…** in the editor menu changes them. The other option, now **Not parameters: run the text as is**, is clearer: it's for text where `:name` is the engine's own syntax. Before, it was easy to take it for "keep my values", and the query failed with `:name` still in it.

## [1.6.1] - 2026-11-15

### Fixes

- **Comparing data by a long key:** on big tables, **Compare data…** ran out of memory when the key was a long text column. Tables now compare by any key, however long.

## [1.6.0] - 2026-11-14

### New
- **Server jobs:** **Scheduled** now has two sections: **In DBine**, the tasks DBine runs, and **On the servers**, the jobs each database server runs on its own. Those include SQL Server Agent jobs, Oracle DBMS_SCHEDULER, pg_cron, pgAgent and TimescaleDB jobs, Snowflake tasks, Databricks jobs, MySQL events, BigQuery scheduled queries, Couchbase backups, CouchDB replications and more. Each job shows its schedule, steps and run history with messages, and offers **Run now**, **Stop**, **Enable** / **Disable** and **View script** where the engine allows them. Jobs that come with the engine are hidden until you show them, and read-only connections only show jobs. **Server jobs** on a connection's menu opens its group.
- **Results kept when DBine closes:** each query editor's result tabs are saved to an encrypted file on your computer, so after closing DBine, or a crash, every editor shows them again as they were, pinned ones included, without running anything. The key never leaves your computer and user; **Settings › General** sets the space they may take, clears them, or turns it off.
- **Monitor metrics that explain themselves:** every metric on the Monitor dashboard says what it measures, how to read it, and the view, query or API field its value comes from. **Metrics** picks which ones show, remembered per engine, and clicking a metric enlarges it to its last hour on a timeline you can zoom.
- **Scheduler designer:** **Scheduled › On the servers** now manages each server's scheduler whole. Every object it has, such as SQL Server Agent jobs, schedules, operators, alerts, proxies and categories, Oracle DBMS_SCHEDULER jobs, programs, schedules, chains and windows, pg_cron, pgAgent and TimescaleDB jobs, events, tasks, transforms and refreshable views, is created, edited and deleted in a designer made for its engine, and the script is shown before anything runs. An edit changes only what changed, in place where the engine allows it; when a change has to recreate an object or loses its history, DBine says so and asks before going on. Where the engine has them, a job can start at one of its steps and have its history cleared, each kind of object has its own actions (run now, open a window, refresh a view…), and the scheduler's own log can be read. The objects the engine owns are protected, and read-only connections show the forms and scripts but change nothing.
- **Named results:** a line comment right above a statement (`-- Customer summary`) names its result. Each named statement gets its own result tab, whether the whole script, a selection or that statement runs, and running it again refreshes that tab in place; the kept-results limit never closes it. A result tab can also be renamed with a double click.
- **Run a single statement from the editor:** when the editor holds two or more statements, a small **▶ Run** (and **Plan**, where the engine has plans) sits above each one, with its name if it has one, and runs only that statement. It can be turned off in **Settings › General**. On Elasticsearch, OpenSearch, Solr, CouchDB, MongoDB, Redis, Valkey, Dragonfly, etcd, KDB+, Cassandra, Neo4j, Cosmos DB, InfluxDB 1 and DynamoDB the editor finds each statement the way the engine runs it, such as a console request with its body or one command per line, so **▶ Run** and running the statement at the cursor work there too.
- **Scheduler actions that ask for values:** some actions on **Scheduled › On the servers** open a form before their script. BigQuery transfers run for past dates, Databricks jobs run with other parameters, TDengine streams recalculate a time range, Oracle running chains change or stop a step, Couchbase merges the backups of a date range, Snowflake tasks run once with another configuration, Elasticsearch transforms start from a time and watches acknowledge only the chosen actions, and OpenSearch monitors acknowledge the chosen alerts. As with every action, the script is shown and confirmed before it runs.
- **Function completion for every engine:** the editor suggests the functions of the connection's engine and version, with their arguments, return type and, when the server gives one, its description; picking one writes `name()` with the cursor inside. Most engines list them from the server, so extensions and your own functions are included; the rest use the functions their documentation lists for that version. Languages without SQL functions get what plays their part: Redis, Valkey, Dragonfly and etcd commands, MongoDB and CouchDB operators, Solr function queries, Cypher and Flux functions, and the SQL lines of the Elasticsearch, OpenSearch and Solr consoles. DataFrame SQL notebook cells get DuckDB's.
- **Power BI and Microsoft Fabric semantic models:** a new engine. Sign in with your Microsoft account (or a service principal), browse workspaces and models with their tables, columns, measures, relationships, hierarchies and roles, and query them in DAX with highlighting and completion, on Pro, Premium Per User and Fabric capacity. Results export and chart like any other. The model's refreshes are server jobs: history, refresh now and the schedule. Model permissions, name, description and deletion are managed from DBine, with the script shown before anything runs.
- **Code quality and Optimize query for DAX:** on Power BI, the editor flags the well-known DAX pitfalls, such as FILTER over a whole table in CALCULATE, IFERROR and ISERROR, `/` instead of DIVIDE, SUMMARIZE with calculated columns and TOPN without ORDER BY. **Optimize query** offers a rewrite for most of them, marked to compare first where the result can change.
- **Compare the results of two queries:** **Compare data** can now compare two queries instead of two tables, on any engines and across them, such as a Power BI measure against a SUM on the source database. Whole results are compared, with a numeric tolerance for rounding; it opens from the compare view or with **Compare with…** in the query editor and on a result.

### Improvements
- **Testing a connection:** when **Test connection** fails, the error shows next to the button, and **What's wrong…** explains it (firewall, timeout, DNS, TLS or credentials) as it does for a saved connection.
- **Monitor processes:** the selected session opens in a panel next to the list, which stays where it was, with its whole statement and **Analyze**, which takes it to the optimizer, besides cancelling it or ending the session. The arrow keys move between sessions.
- **Execution plans:** **Full screen** shows the plan over the whole window, and Esc brings it back.
- **AI conversations and notebook drafts encrypted:** the AI assistant's conversation and history can quote rows it read, and an untitled notebook's draft holds chart points and cell outputs. Both are now kept in encrypted files on your computer, with the key in DBine's vault, instead of in the app's local storage in the clear. What earlier versions kept is moved over on the first start.
- **Apache Drill transfers from servers before 1.19:** the rows that wait for their column types once they no longer fit in memory now go to an encrypted temporary file, whose key exists only in memory, instead of a plain one. A file left behind if DBine closes mid-transfer can't be read.
- **Schemas in Compare data:** each side picks its schema in a list of its own, then a table of that schema, which helps on servers with many schemas.

### Fixes
- **Monitor CPU on Oracle and SQL Server:** the database's CPU is now a share of all the server's CPUs. With several busy cores it read over 100 %, such as 500 % with five.
- **Monitor CPU over 100 % on more engines:** on MySQL, MongoDB, ClickHouse, SAP HANA, Redis, Dragonfly, Elasticsearch, OpenSearch, Solr, InfluxDB, Neo4j, Couchbase, IoTDB, etcd, CockroachDB, openGauss, Trino, Db2, SAP ASE, SQL Anywhere and Informix, the CPU was a share of one core and could read several hundred percent. It's now a share of all the CPUs the server may use.
- **Monitor figures that were off:** TDengine and IoTDB disk and network rates were 1024 times too high or too low, and TDengine 3.3.6 left the connection limit and the databases table empty. SQL Server's storage now counts tempdb at its current size and doesn't count a session once per request. H2's cache and storage sizes are now right, and so are OrientDB's record totals and ClickHouse's cache, which no longer includes the S3 disk cache. Exasol shows the RAM in use instead of the compressed data size, Couchbase's cache ratio counts disk fetches, and counts that stopped at 200 rows now count every row.
- **Comparing data on big tables:** **Compare data…** now compares whole tables, millions of rows on every engine, instead of stopping at 200,000 rows a side. Large tables go through an encrypted local copy that's deleted when the comparison ends. The comparison shows how many rows it has read and can be cancelled, and its counts always add up: rows past the other side's last read row no longer show as only on one side.
- **Pasting a connection string:** a SQL Server or ODBC connection string whose last value was a lone quote or brace (`Password="`) made the import fail; it's now read as that character.
- **Scripts with escaped names:** on ClickHouse and BigQuery, a name with a backslash-escaped backtick no longer splits a script into separate statements when it's opened in a query.
- **openGauss jobs:** enabling a job, or running its script, no longer fails or brings the server down.
- **Dremio reflection scripts:** they wrote `DISTRIBUTE BY` after `PARTITION BY`, which Dremio refuses; the order is now the one Dremio takes.
- **pgAgent jobs:** a user without access to the pgagent schema no longer gets "permission denied for schema pgagent" when listing jobs.
- **Snowflake task graphs:** a graph's finalizer was listed as a separate job; it's now part of its root's job.
- **Choosing the key in Compare data:** after a comparison, picking other tables left the key list with the previous comparison's columns; it now offers the new table's, and a result is dropped as soon as either side changes.
- **Actual plan shortcut:** the tooltip of **Run and include the actual plan** showed ⌘⇧↵ in some languages; it's ⌘⇧L.
- **Security, dependencies:** the QUIC libraries under the HTTP client of DBine and its drivers are updated past three advisories (RUSTSEC-2026-0523, RUSTSEC-2026-0524, RUSTSEC-2026-0538). A server could open more streams than allowed, crash the client or exhaust its memory with a long Retry token, or keep it spinning with a truncated datagram. The updated drivers download by themselves.

## [1.5.0] - 2026-11-11

### New
- **AI in Compare schemas:** columns and tables that look renamed are pointed out, so they can be renamed and keep their data instead of being dropped and added, and **Find renames with AI** finds the ones whose names don't look alike. In the sync dialog, **Review with AI** has the assistant check the script for what can fail or lose data, measuring it with reads you approve, and **Summarize with AI** describes the changes for an approval request or a ticket.
- **AI in Compare data:** **Explain differences** tells what the differences have in common and their likely cause, such as a time zone, a rounding or a sync running late, from counts and typical gaps over all of them. **Filter with AI** turns a request in words into the column filters and the order, and **Suggest key** finds the key of a table without a primary key. The AI never gets the rows' values.
- **Sort and filter in Compare data:** with thousands of differences, sort by any column and filter each one from its three dots (equal, different, greater, contains…), or keep only the rows where a column changed. It works on all the rows, not only those on screen, and "All" then marks only the rows that pass.
- **Result tabs in the query editor:** an earlier run's results can stay in a tab of their own, with its query and the time it ran, so you can go back to them without running the query again. **Pin** a result and later runs open next to it instead of replacing it; **Settings › General** sets how many unpinned results each editor keeps, and a tab's menu runs its query again, copies it or closes the unpinned ones.
- **SSH tunnels from `~/.ssh/config`:** a tunnel can use a `Host` of your SSH config instead of loading the server by hand. DBine uses what OpenSSH resolves for it (server, user, keys, agent), including `ProxyJump` chains where each server signs in with its own user and keys, and `ProxyCommand`, which runs only after you confirm the exact command. It shows the way before you connect.
- **Contexts for the AI assistant:** a new **Contexts** node on each connection and database holds notes the assistant gets in every chat there, such as what a status code means or how a metric is calculated, so you don't repeat them. **Settings › AI assistant** has a text for every conversation. The chat shows which ones are in use and can turn one off for that conversation. They guide the assistant; they don't change what it's allowed to do.
- **KDB+ data sync and clone:** **Compare data** finds and fixes the rows that differ between two kdb+ tables, hashing them on each server so only the changed rows travel, and a migration can clone a kdb+ process into another with its tables, keys, types, attributes, linked columns, functions and views.
- **KDB+ namespaces as schemas:** the explorer groups each namespace's tables, views and functions under it, **New schema…** and **Drop schema…** create and drop namespaces, and migrations into kdb+ keep each source schema as a namespace.
- **KDB+ health check and properties:** the health check reads the process itself (memory against the `-w` limit, garbage collection, interned symbols, slow subscribers, no query timeout, a port without a password, TLS), and **Properties** shows and changes the settings kdb+ lets you change while it runs (`\g`, `\T`, `\P`, `\o`, `\z`, `\w`).
- **KDB+ attributes as indexes:** `s#`, `u#`, `p#` and `g#` show in a table's structure and can be set and removed from the table designer, compare and sync; schema conversion turns them into indexes and back.
- **KDB+ renames:** **Rename…** works on views, functions, variables and namespaces too, besides tables and columns.

### Improvements
- **Schema compare filters by status:** each badge above the list (different, only left, only right, equal) now turns its rows on and off, so you can see only what's equal, or only what's on one side.
- **KDB+ notebook writes and row counts:** a notebook's write cell writes into kdb+ tables in every mode (insert, update by key, insert or update, replace), applied in one step so a failure leaves the table as it was, and the explorer's documentation and migrations get each table's row count without scanning.

### Fixes
- **Security fix in the built-in SQLite:** DBine's own SQLite, used for its settings and for SQLite and libSQL files, is updated to a version that fixes CVE-2026-119375.
- **Security fixes in two libraries:** the Arrow library of the DuckDB driver, and a system library used by DBine and by its DuckDB, SAP HANA and MySQL drivers, are updated to versions that fix memory-safety issues (RUSTSEC-2026-0442, RUSTSEC-2026-0486).
- **SQL Server Windows sign-in (NTLM):** a malicious or intercepted server could make DBine's NTLM answer hide its own MIC flag and service name, or make the SQL Server driver ask for gigabytes of memory. DBine now writes those lengths correctly and checks the server's offsets.
- **AI assistant and other databases:** with Claude Code or Codex, the assistant asks before each structure read the model picks, and it reads another database of the connection only when the connection lists it. Text the server wrote (a table comment, an object's name) can no longer pass itself off as a tool's answer or as your message to the model.
- **SSH profiles from a backup:** saving an SSH profile restored from a backup no longer confirms its command source without asking, and a backup whose profile has an id that isn't a profile's is refused instead of restored.
- **KDB+ reserved names:** DBine never writes into kdb+'s own namespaces (`.z`, `.Q`…), the root or a file, also when a malicious server's name comes bare (`.z`), padded with blanks or as a file handle (`:/path`), as in a schema compare's sync script.
- **Sync scripts between engines:** numbers read from PostgreSQL went into the script as text, so MongoDB and other engines that keep types could store `"9"` instead of `9`, or refuse the script. Each value is now written the way its target column takes it.
- **Compare data with booleans across engines:** PostgreSQL's `true` and `false` didn't match another engine's, so every row of a table with a boolean column showed as different, and the sync script could carry a value the target's column doesn't take. They now compare as what they are.
- **Compare data on large tables:** when a table has more rows than a comparison reads (200,000 per side), each side could read different rows, so a row could show as missing from the other side when it wasn't, and the sync script could delete or insert it. Both sides are now read in key order, and a partial comparison only updates rows found on both sides.
- **Large results in Databricks:** a query whose result passed 25 MiB failed with "Inline byte limit exceeded", even when only its first rows were shown. It now brings the rows you asked for and marks them as partial, and exports and charts read the whole result.
- **Databricks result downloads:** when a part of a result couldn't be downloaded, the error showed its link, which carries a temporary credential. It no longer does.
- **SSH profile picker:** in a connection's SSH tunnel tab, the profile list had shrunk to an empty box. It now takes the row's width and says when the connection uses its own settings.
- **Schema compare with a schema selected:** full-text catalogs and stoplists no longer disappear from the comparison, so their differences show and the script can create the catalog an index needs.
- **Syncing SQL Server full-text indexes:** an index carried to a table whose primary key has another name now uses that table's key, and a difference in that name alone no longer shows as a change. Dropping a full-text catalog or stoplist in schema compare now lists the indexes that use it.
- **Migrations into KDB+:** emptying a kdb+ table to copy it again (or to resume a cut copy) keeps its columns, types and key, instead of leaving it without columns.

## [1.4.2] - 2026-11-04

### New
- **Old SQL Server versions over TLS 1.0/1.1:** DBine connects to SQL Server 2012 and earlier when the server only speaks TLS 1.0 or 1.1. It always tries TLS 1.2 or later first. If the server only accepts an old protocol, DBine says so (naming the server's version) and asks once whether to connect anyway; on yes, it downloads the **SQL Server (TLS 1.0/1.1)** component and remembers the choice for that connection. A **Legacy TLS** indicator shows while it's in use, the certificate is still verified (or pinned with **Trust server certificate**), and the option can be turned off in the connection's SSL tab. Updating the server to TLS 1.2 (SQL Server 2012 SP4) remains the safer fix.

### Improvements
- **Engine logos:** 51 more connection types show their product's logo instead of initials, among them IBM Db2, Informix and Netezza, Vertica, Exasol, InterSystems IRIS, Microsoft Access, Greenplum, StarRocks, OceanBase, TDengine, Materialize, Memgraph, RisingWave and Dremio.

### Fixes
- **Engines without databases (SQLite, libSQL, DuckDB files, KDB+…):** their connection's menu now has **Search the database**, **Health check** and, where the engine has them, **Properties**, which were offered only on database nodes; the command palette offers search and the health check for them too.

## [1.4.1] - 2026-11-03

### New
- **Automatic updates:** DBine checks for a new version when it starts and every 6 hours, downloads and verifies it in the background, and shows **Restart to update** in the status bar when it's ready. If you just quit, the update installs then, and the next start is the new version, with a summary of what's new. Installs that can't update themselves (deb, rpm, MSI, Flatpak) keep the notice with the download link. `DBINE_AUTO_UPDATE=0` turns automatic updates off on managed machines.
- **q in the editor:** KDB+ queries get q syntax highlighting and completion of keywords, built-in functions, tables, columns, functions and namespaced names such as `.u.upd`. ⌘/ comments lines with `/`, and there are more q snippets.
- **KDB+ schema compare, sync and conversion:** compare and sync tables in memory (add, drop, retype and rename columns, change the key), rename tables, and convert schemas between kdb+ and the other engines, with q types and keyed tables mapped to primary keys. Partitioned and splayed tables are refused, with the reason.

### Improvements
- **KDB+ foreign keys, bulk load and charts:** linked columns show as foreign keys in the ER diagram and in jump by key, imports and migrations load rows as typed tables over IPC (100,000 rows in about a second), and charts are aggregated on the server over the whole result.
- **KX logo:** KDB+ connections show KX's logo.

## [1.4.0] - 2026-11-03

### New
- **KDB+ support:** connect to kdb+ processes (plain or over TLS) and work in q: browse the tables, views, functions and variables of every namespace, run q scripts statement by statement, filter, sort and edit table rows from the grid, and watch memory and open connections in the Monitor. On kdb+ 3.6 and later, read-only connections are also enforced by the server (`reval`); on older servers a read-only connection only opens tables and variables. **Copy connection string** gives the q `hopen` handle and PyKX.
- **Databricks sign-in through the browser:** Databricks and Azure Databricks connections can sign in with **Browser sign-in (SSO)**: DBine opens the workspace's sign-in page (Microsoft Entra ID on Azure), so your organization's SSO and MFA work without a personal access token or a service principal. The session renews itself while DBine is open.

### Improvements
- **Permissions to grant come from the server:** in **Users and permissions**, the list of permissions is what that server can grant, read from its own catalog where it has one (SQL Server's `sys.fn_builtin_permissions`, PostgreSQL's ACLs, MySQL's `SHOW PRIVILEGES`, ClickHouse, Oracle, SAP HANA, Redis, MongoDB, Neo4j, Couchbase, OpenSearch…) and from the engine's documentation elsewhere, so it follows the server's version: SQL Server now offers `VIEW DATABASE STATE`, `VIEW DATABASE PERFORMANCE STATE`, `SHOWPLAN` and the rest. It shows only what applies to the target you pick (the whole database, a schema, a table, a procedure…), and the same list feeds **New schema…**. A permission can still be typed.

### Fixes
- **Safer spreadsheet import:** reading `.xls` and `.xlsb` files uses calamine 0.38, so a crafted file can no longer crash DBine or exhaust its memory (RUSTSEC-2026-0436).
- **Text fields keep exactly what you type:** user names, passwords, host names, connection URLs, searches, filters and every other text field no longer get their first letter capitalized, autocorrected or spell-checked by the operating system, so `demo_user` stays `demo_user`. Shift and Caps Lock work as always. The same applies to the connection filter in the phone app.

## [1.3.1] - 2026-11-02

### Improvements
- **Recovering a connection after a network cut:** a connection that failed or is stuck connecting can now be disconnected from its menu, which closes its sessions and its SSH tunnel; connecting again starts from scratch. A query that fails because the connection broke now drops its session and, when the SSH tunnel no longer reaches the server, the tunnel too, so the next query reconnects on its own. Disconnecting asks first when a tab has an open transaction or a statement still running, and an SSH tunnel's connection and sign-in can no longer wait forever.
- **Clearer message when updates can't be checked offline:** without an internet connection, checking for or downloading an update now says the update server can't be reached, instead of showing the network library's error.

### Fixes
- **SSH tunnels, security:** the SSH library is updated past several advisories, the most serious letting a key held in the SSH agent sign without the agent asking for confirmation; a server can no longer stall a tunnel or make DBine use unbounded memory with crafted packets.

## [1.3.0] - 2026-10-30

### New
- **SSH tunnel profiles:** save an SSH tunnel (server, bastions, user and authentication) once as a profile in Settings and pick it in any connection; each connection keeps its own database server. Editing the profile applies to every connection that uses it on its next connect, a connection's current tunnel can be saved as a profile, and the profile's secrets stay in the system keychain.
- **Table columns on hover:** resting the pointer on a table's name in the SQL editor shows its columns with their type, whether they allow nulls, the primary key and each column's comment, for every engine.

### Improvements
- **AI assistant with Claude Code and Codex:** when you ask about another database on the same connection, the assistant reads its tables and columns without switching the tab's database. These models still never receive table rows.

### Fixes
- **SAP HANA on Linux, security:** cancelling a query no longer reads the folder of trusted certificates after the session has removed it, a moment another user of the same computer could have used to plant their own certificate authority.
- **Security, dependencies:** `ctutils` and `crypto-bigint` are updated past their constant-time fixes.
- **Excel export of very long text:** a cell longer than Excel's limit is cut to fit again when it holds characters such as emoji, instead of stopping the export.
- **Trino and Presto, security:** copying or exporting data from a table whose column type is nested deeper than any real schema can no longer crash DBine; the depth limit added in 1.2.2 now covers that path too.

Thanks to [@dylanwu](https://github.com/dylanwu), whose detailed reports led to the three new features in this release.

## [1.2.2] - 2026-10-28

### Fixes
- **Security: critical vulnerability in ZIP handling fixed.** On October 28 a critical vulnerability was published in `zip`, the library DBine uses to read and write ZIP-based files: Excel imports and exports, and the download of the AI assistant's built-in model ([GHSA-m665-v7pm-7grj](https://github.com/advisories/GHSA-m665-v7pm-7grj)). A specially crafted archive could show different contents depending on how it was read. This version moves every part of DBine to the fixed library; it ships a few hours after 1.2.1 for that reason alone, so updating is recommended.
- **Trino and Presto, security:** a column type nested deeper than any real schema (as a malicious server could send) is shown as it came instead of being parsed level by level, so it can no longer crash DBine.

## [1.2.1] - 2026-10-28

### Fixes
- **Column completion follows the query you're writing:** the editor offers only the columns of the tables, CTEs and subqueries the statement under the cursor reads, not those of other statements in the file. A column that two of those tables share is offered once per table, labeled with its alias and inserted qualified (`c.customer_id`), and a CTE's or a derived table's columns are offered in the query and after its alias.
- **Field names in rows and structs:** Trino and Presto `ROW` values, PostgreSQL composite types and Arrow Flight SQL structs show each field under its name, as JSON, also in nested rows, arrays of rows and maps whose values are rows (`[{"customer_id":42,"items":[{"product_name":"demo-product","quantity":2}],"note":null}]` instead of `[[42,[["demo-product",2]],null]]`). `null`, an empty string and an empty array stay distinct. ClickHouse named tuples keep their declared field order.
- **Migrations with a SQL Server login without VIEW DEFINITION:** when the source login could read the tables but not their definitions (common on Azure SQL), the migration script wrote `CHECK ()`, which failed with "Incorrect syntax near ')'", and dropped column defaults without saying so. Now those CHECKs, defaults and computed expressions are left out of the script, and the preview and the run report list each one at the top, with the reason and the `GRANT VIEW DEFINITION` that lets DBine read them. Generated scripts and schema sync say it too, and a sync no longer drops a CHECK on the target because the source couldn't read its own. No engine writes an empty CHECK or DEFAULT anymore.

## [1.2.0] - 2026-10-27

### New
- **Ukrainian and Polish:** DBine and the phone app are available in Українська and Polski, including server messages and the AI assistant. Pick the language in **Settings › General › Language**, or DBine follows the system's.
- **Indonesian:** DBine and the phone app are available in Bahasa Indonesia, including server messages and the AI assistant. Pick the language in **Settings › General › Language**, or DBine follows the system's.

### Improvements
- **Completion across databases:** on engines where one query can read another database of the same connection (ClickHouse, MySQL and MariaDB, SQL Server, Snowflake, Databricks, Trino, BigQuery, Oracle and more), the editor offers the other databases' names, their tables after `other_db.` and their columns after a table or an alias, also in joins between databases. Each database's tables are read the first time you type its name with a dot.
- **DuckDB engine updated to 2.0.0:** local DuckDB files and DataFrame SQL in notebooks now run on DuckDB 2.0.0 (up from 1.5.5). New database files use DuckDB 2.0's storage format, which older DuckDB versions cannot open; existing files continue to open and remain readable by the version that created them.
- **Connection encryption for SQL Server, PostgreSQL and MySQL:** the connection form shows each engine's own TLS options, with the names its tools use: `Encrypt` (Optional, Mandatory, Strict), `TrustServerCertificate`, `ServerCertificate` and `HostNameInCertificate` for SQL Server and Azure SQL; `sslmode` and `sslrootcert` for PostgreSQL and its family; `ssl-mode` and `ssl-ca` for MySQL and its family; `ssl`, `ssl-verify-server-cert` and `ssl-ca` for MariaDB and OceanBase. New connections are encrypted and check the server's certificate, and each setting can be turned off. Saved connections keep working exactly as before. Through an SSH tunnel the certificate is checked against the real server's name, and a certificate failure says which option to change. MySQL's `PREFERRED` falls back to an unencrypted connection only when the server doesn't offer TLS, before any password is sent.
- **Connection encryption for InfluxDB, IoTDB, ksqlDB, TDengine, Phoenix, Arrow Flight SQL and the cloud services:** the connection form shows each engine's own TLS options: `ssl` and `unsafeSsl` for InfluxDB 1, the URL scheme with `skip-verify` (InfluxDB 2) or `tls-no-verify` and `tls-ca` (InfluxDB 3), `use_ssl` and `ca_certs` for IoTDB and TimechoDB, `useTls`, `verifyHost` and `trustStore` for ksqlDB, `useSSL` for TDengine, the URL scheme, `hostname_verification` and `truststore` for Phoenix and Avatica, `useEncryption` and `tlsRootCerts` for Flight SQL, and `DisableServerCertificateValidation` for the Cosmos DB emulator; where an engine's tools have no name for skipping the check or for the CA file, curl's `insecure` and `cacert`. New connections are encrypted and check the server's certificate, and each setting can be turned off. Saved connections keep working exactly as before. Through an SSH tunnel the certificate is checked against the real server's name, and a certificate failure or a server without TLS is reported as such. BigQuery, Spanner, DynamoDB, Athena, Snowflake, Databricks and libSQL always use verified HTTPS, except an emulator endpoint typed as `http://`.
- **Keyboard and screen readers:** a visible focus ring shows where the keyboard is; list rows, cards, sortable headers and collapsible sections can be reached with Tab and used with Enter or Space; context menus work with the arrow keys; icon-only buttons have names a screen reader reads; the result of a query (finished, or failed with its error) is announced; animations stop when the system asks for reduced motion; and secondary text has more contrast in both themes.

### Fixes
- **"Don't verify" now pins the server's certificate, security:** a connection that doesn't verify the server's certificate (`sslmode=require`, `insecure`, `bolt+ssc`, `validate=false`…) accepts the certificate the server presents the first time and from then on only that one, on PostgreSQL and its family, the HTTP engines (ClickHouse, Elasticsearch and OpenSearch, CouchDB, Trino, InfluxDB and more), Neo4j, Neptune, Redis and Cassandra. If the certificate changes, the connection stops and shows both fingerprints, with **Trust the new certificate** for a server that renewed it; the SSL/TLS tab shows the pinned fingerprint, with **Forget**. Saved connections pin on their next connect. `verify-ca` and the options that skip only the host name now check the whole chain against the CA instead of accepting any certificate. SQL Server, MySQL, MariaDB, MongoDB and SAP HANA keep their clients' own behaviour.
- **New databases show up without reconnecting:** a database created with `CREATE DATABASE` in a query (or dropped, or renamed) appears in the explorer and the database lists at once, and opening a database list (migration, compare, subset, backups, permissions, the query's database picker…) reads it again, so one created from another tool shows up too.
- **Importing from SQL Server Management Studio:** besides the registered servers, DBine now imports the servers SSMS's Connect dialog remembers (its connection history), with their login, database and encryption settings, from SSMS 18 to 20 and the new folders of SSMS 21 and later. On macOS and Linux, the file dialog now accepts `RegSrvr.xml`, `UserSettings.xml` and `.regsrvr` files (and DataGrip's `dataSources.xml`); before, only JSON files could be picked.
- **Importing connection strings keeps their encryption settings:** a pasted or imported string now brings its TLS options as the engine's own: SQL Server's `Encrypt` (including `Strict`) and `HostNameInCertificate`, PostgreSQL's `sslmode` as written (`require` no longer becomes a verified connection), MySQL's `ssl-mode` and Connector/J's `useSSL`, MariaDB's `sslMode`, and the `rediss://`, `bolt+s://` and `bolt+ssc://` schemes. A string without TLS settings imports as its own client would connect. The same applies to connections imported from DBeaver, DataGrip and the other JetBrains IDEs, DbGate and Azure Data Studio.
- **Certificate errors on macOS and Windows:** a server certificate the system doesn't trust ("The certificate was not trusted", "issued by an authority that is not trusted", "The target principal name is incorrect") is now recognized as such, and the message says which TLS option to change instead of showing a generic TLS error.
- **ClickHouse 22.8 and older:** connecting no longer fails with `Unknown setting http_write_exception_in_output_format`; DBine stops asking for that setting on servers that don't have it.
- **Notebooks, Python export:** a PostgreSQL connection that checks the server's certificate is exported with `sslmode=verify-full`, as **Copy connection string** does, instead of `require`, which doesn't check it.
- **HashiCorp Vault, security:** a password source's Vault address must be `https://`; plain `http://` is accepted only for a Vault on this computer, as for the other secret managers, so the Vault token never travels in clear over the network.

## [1.1.0] - 2026-10-21

### New
- **Cloud sync status at a glance:** the status bar shows **Synced** with a green dot, **Pending** in amber while a change waits to upload, and red on an error; hover for the last sync time, click for the sync settings.
- **Copy connection string:** right-click a connection (or use the button in its form) and pick **Copy connection string…** to get it as a URI, ADO.NET, JDBC, SQLAlchemy, ODBC, libpq, Node.js or Go string, whichever apply to its engine, for any database, with its TLS and sign-in settings. The password is left out (a `${DB_PASSWORD}` placeholder) unless you turn on **Include password**; then it's fetched when you copy, and cleared from the clipboard a minute later if it's still there.
- **Send a message** step in scheduled tasks: post how the run went to Microsoft Teams, Slack, Telegram or ntfy, with the task's variables (`{results}` lists what each step did), **Only if…** like the email step, and a **Test** button. The webhook URL and tokens are kept in the keychain, never in the task, and messages go only over HTTPS to the service's own servers.

### Fixes
- **SSH tunnels, security:** the SSH library is updated to fix two advisories (CVE-2026-111061, a denial of service through the SSH agent, and CVE-2026-111062).
- **RSA keys, security:** signing in to SSH with an RSA key, and opening Zoho Vault's and Bitwarden's organization keys, now run in AWS-LC in constant time, so the timing leak in the RSA library (RUSTSEC-2023-0071, "Marvin") no longer applies. RSA keys sign with SHA-256 or SHA-512; a server that only accepts SHA-1 (`ssh-rsa`) asks for an Ed25519 or ECDSA key, or the SSH agent.
- **TLS, security:** the TLS library and its certificate checks are updated in DBine and in 33 drivers (RUSTSEC-2026-0346 to 0349 and 0381 to 0383), so certificates from distrusted authorities are refused. The updated drivers download by themselves.
- **Built-in AI engine:** unpacking the engine keeps only the files' read, write and run permissions.
- **Scheduled tasks, security:** `{results}` and `{alerts}` only fill in the text of mails and messages. A script's SQL, a file or folder name, an address or an attachment path no longer takes them, so a database error echoing crafted data can't turn into SQL or a path.
- **Scheduled task messages:** `{results}` and `{alerts}` in a message or a mail come in DBine's interface language instead of always in Spanish, also when the task runs with DBine closed.
- **Notebooks, big DataFrame SQL results:** **Advanced export… › All** writes the whole result, not just the rows shown. The cell's SQL runs again in DuckDB over the DataFrames its last run read, without reading files or querying the sources again. Its charts start computed over the whole result, and you can switch that off. When a result is cut, the grid also says that sorting and **Copy all** only cover the loaded rows.

## [1.0.0] - 2026-10-19

### New
- **Light theme:** a light theme and a **Same as system** option (the default) that follows your OS as it changes; interface zoom with Cmd/Ctrl + "+", "−", "0" or the mouse wheel, and separate font sizes for the editor and the results grid, in **Settings › General**.
- **Vim mode and your own shortcuts:** Vim mode for the SQL editor (Settings › General), and every keyboard shortcut can be changed in **Settings › Keyboard shortcuts**, with search, reset and conflict warnings.
- **Split editor:** up to three editor groups side by side or one above the other (the tab's menu, the tab strip's button or Cmd/Ctrl+\); drag tabs between groups or onto a group's right or bottom half to split it. The layout is restored on restart.
- **Cloud sign-in for managed databases:** PostgreSQL and MySQL connections to Amazon RDS and Aurora, Google Cloud SQL and AlloyDB, and Azure Database can sign in with **AWS IAM**, **Google Cloud IAM** or **Microsoft Entra ID**. DBine makes a fresh token from your AWS profile (SSO included), gcloud or az before every connection, so there are no more tokens to paste that expire in 15 minutes, and **Test** shows which identity signed in.
- **Passwords from a command or a secret manager:** any secret field of any engine, and the SSH tunnel's password and key passphrase, can take its value from a command, 1Password, HashiCorp Vault, AWS Secrets Manager, Azure Key Vault or Google Secret Manager. It's fetched at each connection and kept in memory only, with a JSON key option and a per-field Test that shows only the length. A command or secret-manager setting that came from an import or a restored backup runs only after you confirm it on this computer.
- **KeePass and Zoho Vault as password sources:** any secret field (and the SSH tunnel's) can take its value from an entry of a KeePass database (.kdbx, read by DBine itself; master password from the keychain, asked when connecting or from a command; optional key file) or from a Zoho Vault secret (any data centre, decrypted on your computer with your master passphrase), with the connection's user taken from the same entry if you want.
- **Vault database credentials, CyberArk and Delinea as password sources:** connection passwords can come from HashiCorp Vault's database secrets engine (credentials made for the connection, renewed while it's open and revoked when it closes; AppRole sign-in for Vault too), CyberArk Conjur, CyberArk's Central Credential Provider (with client certificates) and Delinea Secret Server.
- **Bitwarden, Bitwarden Secrets Manager and AWS Parameter Store as password sources:** any secret field (and the SSH tunnel's) can take its value from a Bitwarden item, personal or an organization's, on bitwarden.com, bitwarden.eu or your own server, decrypted on your computer with your master password; from a Bitwarden Secrets Manager secret (with a machine account's access token); or from an AWS Systems Manager parameter (SecureString, String or one element of a StringList), with a JSON key and the connection's user from the same item if you want.
- **Credentials first, and browse your secret manager:** the connection form asks for **Credentials** first: keep the password in the keychain, ask for it every time, or take the user and password from a command line or a secret manager, whose fields replace them. A **Browse** button lists a manager's entries and their field names so you can pick them instead of typing references; it shows names only, never values.
- **User and password from the entry:** with KeePass, Bitwarden, 1Password, Zoho Vault, Delinea or CyberArk CCP as the credentials, both the user and the password come from the entry, and **Advanced settings** lets you pick other fields from the entry's own list. Every source asks for its sign-in first and the entry last, and Browse is ready once that's filled.
- **Zoho Vault accounts, connected once:** a guided **Connect Zoho Vault** assistant walks you through Zoho's console, finds your data centre and checks your master passphrase; then any connection just picks the account. Accounts stay on this computer and are managed in **Settings › Secret managers**.
- **Accounts for every secret manager:** Bitwarden, Bitwarden Secrets Manager, HashiCorp Vault and OpenBao, Delinea, CyberArk Conjur and Central Credential Provider, 1Password, AWS, Azure Key Vault, Google Secret Manager and KeePass now connect once in **Settings › Secret managers** with a guided assistant that explains where each value is, checks the account live and shows who signed in; then any connection just picks the account, and credentials only go to that manager's own server.
- **Azure tenants to choose from:** the Azure Key Vault account assistant lists your Microsoft Entra tenants (you can still type one), and when you aren't signed in to the chosen tenant it shows the `az login --tenant` command to copy.
- **Autocomplete in DataFrame SQL cells:** the cells above are suggested as tables (even ones that haven't run yet), with their columns after `name.` or an alias and in the select list, and DuckDB's file readers after FROM and JOIN; picking a reader puts the cursor between its quotes, where **Choose file…** opens the file dialog. The table list after FROM no longer closes by itself while the notebook refreshes.
- **Map view:** results with geometry columns (PostGIS, MySQL, SQL Server, SQLite/SpatiaLite, DuckDB, MongoDB, Elasticsearch and more) or latitude/longitude columns can be shown on a map, drawn on this machine over a built-in offline world map. Detailed online map tiles can be turned on in **Settings › Maps**; the provider then sees which area you're looking at, never the data.
- **Oracle on the map:** SDO_GEOMETRY columns now show on the results map, both in table data and in your own queries (converted on the server to WKT with their SRID); those cells are read-only in the grid.
- **Open data files directly:** SQLite, DuckDB, CSV, TSV, Parquet, JSON and Excel files open by double-clicking them or using "Open with DBine", by dropping them on the window, or with **File › Open…** (Cmd/Ctrl+O). Each one opens as a temporary connection you can keep with **Save connection**, and data files show their first 1,000 rows right away.
- **Command palette:** Cmd/Ctrl+Shift+P finds and runs any action, showing only what the current engine supports, and **Go to…** (Cmd/Ctrl+P) jumps to connections, databases, tables, views, routines, saved queries and open tabs. Every palette action can also be given its own shortcut.
- **Jump to related rows:** in a table's data or a query's results, **Go to referenced row** (or Cmd/Ctrl+click) opens the parent table filtered by that foreign key, and **Rows that reference it** opens each child table filtered by the value, composite keys included. On every engine with foreign keys.
- **SQL notebooks:** **File › New notebook** opens a notebook: SQL cells that run on any connection, each keeping its result and chart under it, and text cells to explain them. It's saved as a standard Jupyter `.ipynb` that GitHub, VS Code and Jupyter show, and Azure Data Studio and Jupyter `%%sql` notebooks open too. The file keeps a preview of each result (100 rows and 1 MB per cell, in **Settings › Notebooks**) with its total rows, time and duration, never connection details or passwords; inside a project, notebooks are saved without results unless you turn them on. The assistant can explain a result, propose the next cell or a grouped version of a large query, without seeing the rows. Export to HTML or Markdown.
- **Charts over the whole result:** charts are computed over every row of the result, not only the rows loaded in the grid. On SQL engines the grouping runs on the server, in a notebook's DataFrame SQL cells DuckDB does it, and on the other engines DBine does it.
- **More chart kinds:** histogram, heatmap, box plot (with whiskers and outliers), bars with lines, and KPI (the total of the whole result).
- **Several charts per notebook cell:** a notebook cell can show more than one chart of its result, and it remembers which source its map uses.
- **Charts in notebook exports:** notebooks exported to HTML or Markdown include their charts as images.
- **Join results from different databases in a notebook:** each cell's result is a DataFrame with the cell's name (shown and editable in its header), and a **DataFrame SQL** cell queries and joins the DataFrames above it as tables with DuckDB's SQL and no connection, so one cell can join a PostgreSQL result with a SQL Server one and a MongoDB one. It runs in a DuckDB database in memory that can't write files or reach the network, and is dropped when the notebook closes; each source's rows come from its run in this session or its query run again, read-only, on its own connection (up to 1,000,000 rows per DataFrame, in **Settings › Notebooks**).
- **Notebooks as scheduled reports:** a scheduled task can run a notebook with DBine closed (**Run a notebook**), save the executed copy and export it to HTML or Markdown, and the next **Send an email** step can attach it or send the HTML export as the email's body. Nothing is asked unattended: it reads only files with **Always allow** for that notebook, runs on environments that ask for confirmation only with the step's explicit permission, and its cells that change data join the task's approval. Scheduled exports include tables; charts are included when exporting from the app.
- **Local files in DataFrame SQL cells:** a DataFrame SQL cell can read CSV, Parquet, JSON or NDJSON and Excel files on your computer with `read_csv`, `read_parquet`, `read_json` and `read_xlsx`, including patterns such as `data/*.csv` and lists of files, geographic files (GeoJSON, Shapefile with its companion files, GeoPackage, KML, GPX, FlatGeobuf) with `st_read`, and tables of SQLite and DuckDB database files with `sqlite_scan` and `read_duckdb`, each one a DataFrame it can join with the results of cells from any engine; geometries keep working with spatial functions such as `ST_Contains` and show on the map. Files are only read, never written. Before reading a file for the first time, the notebook asks: allow it for this run, always for this notebook on this computer (a pattern covers its new files), or deny it; credentials, keys, shell history and system files are never read. If a file's content changed since the last run, the result says so. Settings › Notebooks lists the files each notebook may read, and lets you remove them. The same readers also read files from the web (`https://`) and from Amazon S3, Google Cloud Storage and Azure Blob Storage (`s3://`, `gs://`, `az://`, `abfss://`, with patterns such as `s3://bucket/2026/*.parquet`), with the same approval, which shows the server first; DBine downloads them itself to a private temporary folder that is removed after the read, using this computer's AWS, Google Cloud or Azure sign-in (an AWS profile can be chosen in Settings › Notebooks), and never reaches local or private network addresses, follows redirects to other servers or accepts credentials in the URL. A GeoPackage open in another program now includes the changes still in its `-wal`.
- **Export a notebook as a Python notebook:** **Export › Python notebook (.ipynb)** writes a Jupyter notebook that reproduces it: one SQLAlchemy engine (or the engine's own Python client, such as pymongo or redis) per connection, each query cell read into a pandas DataFrame with the cell's name, DataFrame SQL cells run with DuckDB over those DataFrames, and text cells as Markdown. Passwords and tokens are never exported: the code reads them from environment variables, which the first cell lists with the packages to install. Results are left out unless you choose to include the previews.
- **Write a DataFrame into a table from a notebook:** a **write cell** (added under any cell with **Write to a table…**) writes a cell's whole result into a table of SQL Server, PostgreSQL, MySQL, MariaDB, Oracle, SQLite, DuckDB, MongoDB and more: insert, update by key, insert or update, or replace the table's contents, with a column mapping, a preview, and a new table if you want one. Every write asks first, showing where, how and how many rows (production connections ask you to type the table's name), runs in one transaction where the engine has them, and read-only connections are never written. In a scheduled task, a write cell runs only when the step authorizes that cell, table and mode.
- **Notebook parameters:** a notebook can define parameters (text, number, date, date and time, boolean or a fixed list, with a default) that its cells use as `{{name}}`; running asks for the missing values, each value goes to the database as data (bound by the driver, or quoted by the engine's own rules), and every result shows the values that produced it.
- **Five more languages:** DBine and its phone app now speak German, Russian, Simplified Chinese, Japanese and Korean, besides Spanish, English, Portuguese, French and Italian; the language follows your system's, and only the one in use is loaded.

### Improvements
- **Signed on macOS:** the macOS app is signed with an Apple Developer ID and notarized by Apple, so it opens without the "can't verify the developer" warning or any terminal command. The first time the signed version opens, macOS asks once whether DBine may use its key in the keychain: choose **Always Allow**.
- **Cloud sign-in only trusts the instance's certificate:** connections that sign in with AWS IAM, Google Cloud IAM or Microsoft Entra, and Cloud SQL and AlloyDB connections with the instance's CA file, now accept only that CA (or Amazon's RDS bundle), not any public certificate, before sending a token or password. A server that asks for the password in cleartext while **Trust server certificate** is on now fails instead of receiving it.
- **Signed on Windows:** the Windows installer and the app are signed with a code-signing certificate, so Windows shows who publishes DBine instead of "Unknown publisher".

### Fixes
- **Server monitor:** its figures, tables and notes are translated in every engine, instead of showing some labels in Spanish.
- **AI assistant and optimizer:** the instructions to the model are in the interface's language, so a local model answers in that language instead of in Spanish. The line that tells what was sent to the model is translated too.

## [0.1.14] - 2026-10-17

### New
- **DBine on your phone (Android):** in **Settings › Devices**, turn on **Allow phones** and pair the DBine phone app by scanning a QR code, then confirm on the computer that both screens show the same code. From the phone you see each connection's Monitor, who is blocking whom, the sessions running now and a database's health check; in **Activity**, the queries you run in DBine's editor and the scheduled tasks, with their detail. If you allow that phone, you end a session, cancel a query, or run or cancel a task, each time with your fingerprint, face or PIN. The phone notifies you when a long query finishes and when a task fails or alerts, also with the app closed (every 15 minutes). Your connections and passwords never leave the computer: the phone asks DBine over an end-to-end encrypted channel.
- **Phone access from outside your network:** off by default (local network only). Turn it on in **Settings › Devices › Outside the local network**, through your own relay server or iroh's public servers, which see IP addresses but never the content. How it's protected: [dbine.com/phone-security](https://dbine.com/en/phone-security).
- **Long queries keep the computer awake:** while a query from the editor has been running for 30 seconds or more, DBine keeps the computer from going to sleep, so the connection isn't dropped.
- **Phone app download:** the phone app (Android) is published with every release and on dbine.com.

## [0.1.13] - 2026-10-16

### Improvements
- **Support the project:** the heart button (**Support the project**), its reminder and **Help › Support the project** open Buy Me a Coffee.
- **Script data for chosen tables:** in **Generate database script**, when **Data (INSERT)** is ticked you can keep data for every table or pick which ones get it, from a list with a filter, so the script can carry the structure of the whole database and the rows of just a few tables.
- **Database menu:** **Export database…** is gone. It opened the same dialog as **Generate script…**, which stays and does everything it did (structure, data and saving to a file).
- **Usage statistics:** when the statistics server doesn't answer or fails, DBine retries for up to an hour instead of dropping the event. Nothing else about what's sent changes, and turning statistics off stops any pending retry.
- **Flatpak download:** each release now includes a `.flatpak` file for Linux (`x86_64` and `aarch64`), to install with `flatpak install --user ./dbine-X.Y.Z-x86_64.flatpak`; Flatpak fetches the GNOME runtime from Flathub by itself. It doesn't update itself: install the next version's file the same way.

## [0.1.12] - 2026-10-15

### New
- **Flathub:** DBine is submitted to Flathub as `io.addlayer.dbine`. That build includes every driver, DuckDB and the AI assistant's engine, so nothing is downloaded on first use, and Flatpak keeps it updated instead of DBine. Inside the sandbox, the Azure firewall action explains that it can't use the Azure CLI and offers the portal, T-SQL or a terminal, and scheduled tasks are saved but can't be registered with the system scheduler.
- **winget:** DBine is submitted to winget on Windows as `AddLayer.DBine` (`winget install AddLayer.DBine` once it's accepted), and each new version reaches it by itself. Installed with winget, DBine still updates itself as before.

### Improvements
- **New app identifier:** DBine is now `io.addlayer.dbine`. On the first start after updating, your connections, saved passwords, open tabs, assistant chats, settings and scheduled tasks are copied over by themselves; the previous version's data is left as it was, so going back to it loses nothing. On Windows and Linux a large AI model may be downloaded again. On macOS the keychain may ask once for access, and some privacy permissions (such as local network access) may be asked again; on Windows, a taskbar pin made with an older version may need pinning again.

## [0.1.11] - 2026-10-13

### New
- **Sort by column:** click a column header in a table's data to sort by it (again for descending, a third time to clear; Shift+click adds more columns). The database sorts the whole table where the engine allows it, the same way filters work; elsewhere, or when the server refuses the order, the loaded rows are sorted and a notice says why. Query results can be sorted the same way.
- **Status bar controls:** on a query tab, the blue status bar now holds the connection, the database, the transaction mode (Auto by default, or Manual) and the row limit. Click any of them to change it with a quick picker, like in VS Code. The query toolbar no longer loses buttons when the sidebar is wide: what doesn't fit goes under a **…** menu.
- **Send feedback:** a button at the bottom of the activity bar opens a short form to report a bug, suggest an improvement, request a new engine or ask a question. GitHub opens with the issue already filled in and labeled, so you only press Create. Optional diagnostics (DBine version, OS, language, and the active connection's engine and server version) are shown before they're included, and never carry servers, users, database names or queries.

### Improvements
- **Long text in the grid:** resting on a cell whose text doesn't fit shows it whole in a tooltip that keeps line breaks and can be scrolled and selected.
- **When a connection fails:** expanding a connection connects first and shows **Connecting…**; the tree appears only once the server answers (then instantly, from what DBine remembers, while it refreshes). If it can't connect, the connection shows a banner with **Retry** and **What's wrong…**, and tabs (a table's data, a query run, and the other tools) show the same error instead of staying blank. If the connection drops later, it goes back to the banner. **What's wrong…** explains the failure (firewall, timeout, refused, host name, certificate or login) and what to check, and on Azure SQL it can add your IP to the server's firewall with your Azure CLI login, after confirming the server, rule and IP. Works on every engine; the cause is most precise on SQL Server, Azure SQL, PostgreSQL and MySQL.

### Fixes
- **Query editor:** a tab whose connection isn't open yet (for example, restored at startup) completes schema, table and column names again: asking for completion opens the connection and the list appears when the names arrive. Snippets no longer join the list after a dot.
- **Query editor:** the completion list and hints open upwards when you type on the last lines, instead of hiding under the results.
- **Azure SQL firewall:** **Add my IP** only uses this machine's public IP, looked up over HTTPS and checked again before the rule is created. An IP named in a server's error message is shown as unverified and never used.
- **Retry after a failed connection:** if the tab moved to another connection or database in the meantime, retrying asks for the production confirmation again.
- **Rename on Snowflake and Trino, Presto and Starburst:** what names the renamed object (views, materialized views, functions, procedures and, on Snowflake, tasks, streams and dynamic tables) is listed for you to fix by hand instead of being re-created, so it keeps its owner and security settings. The rename is also refused when stored code would split into several statements, and rewriting dependents no longer changes who the code runs as (`DEFINER`, `SQL SECURITY`, `AUTHID`, `EXECUTE AS`).
- **Queries from AI clients and the assistant:** a query runs without asking only when the database enforces it as read-only and it calls nothing but the engine's built-in, side-effect-free functions. One that calls any other function (a user's function, or one that acts outside the transaction such as pausing replication or taking a lock) waits for your approval first.

## [0.1.10] - 2026-10-10

### New
- **Drivers update on their own, apart from the app:** DBine looks in a signed index for the newest driver compatible with your version, downloads it in the background and goes back to the previous one if something fails. In Settings › Drivers there is a **Check for updates** button, the status of each driver and **Roll back**. A driver can be released on its own, without a new app version.
- **Rename a database:** **Rename…** on a database in the explorer. The dialog shows the other sessions open on it (which the rename ends), whether the new name exists, how many objects move and the full script. Afterwards the connection's default database, open tabs, saved queries, migrations, project targets and scheduled task steps follow the new name; tasks that change data in it ask for approval again. Available in SQL Server, Azure SQL, Babelfish, the PostgreSQL family, MySQL, MariaDB, Snowflake and MongoDB; where the engine can't rename (or move) a database, it isn't offered.
- **Which column is this value?** In an `INSERT … VALUES`, placing the cursor on a value shows a tooltip with its column (for example "Column 14 of 48: Name") and highlights that column in the list. Without a column list, it uses the table's columns in order. Works on every SQL and CQL engine.
- **More ways to sign in to SQL Server with Microsoft Entra ID:** interactive with MFA (in the browser), integrated (the Windows account, through the organization's federated ADFS), managed identity and default (environment variables, managed identity, Azure CLI or Azure Developer CLI). The token is kept while DBine runs and renewed before it expires.
- **Map a login to a database:** **Assign login…** in Users and permissions creates the database user for a server login that already exists (`CREATE USER … FOR LOGIN`, with its default schema), listing the logins that don't have a user there yet. Available in SQL Server, Azure SQL Database (the login is typed there), Babelfish and SAP ASE.

### Improvements
- **What each version brings:** the new-version notice shows its changes and those of the versions in between, starting from the one you have installed, in the app's language.
- **Old app versions:** from now on, an app older than the last five versions has to update in order to download new drivers. The drivers it already has installed keep working.
- **Users and permissions:** changes are queued and applied together. A **pending changes** bar lists them, one review shows the whole script, and they run one at a time: applied ones leave the list and, if one fails, it and the rest stay pending.
- **Reads by MCP clients and the AI assistant are protected by the database itself:**
  - **Enforced by the server:** on the PostgreSQL family, MySQL, MariaDB, SQLite and libSQL, each read runs as a single statement inside a read-only transaction that the server enforces and DBine always rolls back.
  - **Approval:** on the other engines, every read asks for your approval in DBine, the same way writes do. The approval dialog says whether it's a read or a write, and **Approve all** applies to reads and writes separately.
  - **Write check:** DBine still checks each query for writes, as an extra layer.

### Fixes
- **Read-only is stricter:** the queries of MCP clients at the Read level, the AI assistant and read-only connections are checked word by word, not only by their first word. They now refuse:
  - a write hidden after a read in a SQL Server batch;
  - a data-modifying `WITH`;
  - `SELECT … INTO`, `EXEC` and `SET`;
  - functions that act outside the query, such as `set_config`, `dblink_exec` and `xp_cmdshell`.

  An estimated plan refuses scripts that would turn plan mode off, so AI alternatives in **Optimize query** can't run anything. Scheduled tasks whose scripts now count as writing ask to be approved again.
- **Library with git:** a shared repository can no longer make DBine read, write or delete files outside the Library's folder.
- **SSH tunnels:** each server's host key is checked on its own. A key accepted for a jump host no longer counts for the next server, `known_hosts` is checked first and a changed key is always refused. Servers you accepted before are asked once more. The tunnel's local port only serves your own user's programs.
- **Cloud backup:** a backup file someone else modified can no longer weaken the encryption of your next upload.
- **libSQL / Turso:** an `authToken` in a pasted URL is kept in the system keychain, not in the connection's address, name or history. Connections saved before are cleaned up when DBine starts.
- **Document the database:** column names can't inject HTML into the Markdown data dictionary.
- **Task notifications on Windows:** a database error message can no longer run commands through the notification. Notifications on macOS and Linux get the text as separate arguments too.
- **SSH tunnels:** a server whose key you accepted in DBine and that now presents a different one is refused, instead of asking you again. The connection's SSH section lists the accepted servers, each with **Forget**.
- **SQL against PostgreSQL:** string values are written as `E'…'` with backslashes escaped, so a value can't end the string early on a server with `standard_conforming_strings` off. This covers the PostgreSQL family, CockroachDB and similar engines.
- **Snowflake scripts:** a backslash inside a `"quoted name"` no longer changes where a statement ends.
- **CSV and TSV export:** text cells and column names that start with `=`, `+`, `-`, `@`, a tab or a carriage return get a `'` in front, so spreadsheets don't run them as formulas. Numbers are never changed. An option in the export dialog turns it off.
- **Discarding changes in Projects:** a file named like a pattern (`*`) only discards that file.
- **Copy a subset:** masking uses a new random 256-bit key on every run.
- **Driver updates:** the app never accepts a driver index older than the one it was released with, even on a new installation, nor one that has stopped being renewed. Installed drivers keep working either way.
- Connection import, the linter and the health check no longer stop on accented or other multi-byte characters.
- **Read-only on SQL Server:** each query runs in a transaction that is always rolled back. Backups, restores, enabling or disabling triggers, text-pointer writes, Service Broker and transaction statements are refused when they come after a read in the same batch.
- **Read-only on PostgreSQL:** names written with Unicode escapes (`U&"…"`) are refused, so a forbidden function can't be called under another spelling.
- **CSV and TSV export:** the formula protection also applies to text stored in columns declared as numbers, which SQLite allows.
- **Generated scripts:** object names from the server can't end a comment and run as code. This covers the fixes suggested by **Health check**, and the users, backup and structure scripts. ClickHouse names with a backslash are quoted correctly.
- **Read-only:** a statement that doesn't start with a word, such as a bracketed name that runs a procedure on SQL Server, is refused. The words inside parenthesized reads are checked too.
- **Modify table:** the warnings in the script you open as a query stay on their comment line.
- **Passwords and secret options** are masked wherever they're edited, including backup steps in scheduled tasks.
- **View dependencies and Rename** no longer stop on routines with unusual quoted names.
- **Read-only on SQL Server:** a batch can only start with `SELECT`, `WITH`, `USE` or `PRINT`. What follows `SHOW`, `DESCRIBE` or `PRAGMA` is checked on every engine.
- **Import connections:** an Oracle JDBC URL with a user and password keeps them out of the connection's name: the password goes to the system keychain.
- **Read-only on SQL Server:** a procedure whose name starts like `print_` or `select1` is no longer taken for a read.
- **Import connections:** an Oracle password containing `@` is kept whole in the system keychain.
- **SSH tunnels on Linux:** the tunnel's local port only trusts open connections from your own user.
- **Read-only:** a query with a lone carriage return or an unusual Unicode space is refused, because engines disagree on where a comment or a statement ends there. Functions with side effects are refused too: `load_extension` in SQLite, `pg_notify` and logical replication reads in PostgreSQL, and session or query cancellation in Snowflake.
- **Import connections:** a SQL Server URL with no host no longer puts its password in the connection's name.
- **Users and permissions:** the preview hides PostgreSQL passwords in every form.
- **Read-only:** queries that take locks other sessions wait on are refused, for example `pg_advisory_lock`, `GET_LOCK`, `LOCK IN SHARE MODE` and `FOR SHARE`.
- **Snowflake and Cassandra:** `//` comments are read the way the server reads them.
- **Read-only SQL Server connections** refuse lock hints and `WAITFOR`.
- **Read-only connections** refuse advancing a sequence (`NEXT VALUE FOR`, `.NEXTVAL`).
- **Rename:**
  - On every engine, a dependent whose code would split into more than one statement is refused.
  - Snowflake routine bodies containing `$$` are kept whole.
  - OrientDB names that DBine couldn't quote safely are refused.
- **SQL export:** string values are written the way the source engine reads them, so they come back exact when you run the script there. They also can't add statements on an engine that reads backslashes differently.
  - **PostgreSQL, SQL Server, Oracle, SQLite, DuckDB, Firebird, SAP HANA, Trino, Db2, Teradata, Vertica, Exasol, Netezza and Dremio:** a backslash is written with the engine's own character function, so no backslash appears inside a string. Firebird scripts carry one row per `INSERT`, which is all Firebird accepts.
  - **Engines that read backslash escapes** (MySQL, ClickHouse, Snowflake, Redshift…): backslashes and quotes are escaped the way those engines read them.
  - **Unknown sources** (a grid from several databases) get a form that's safe on any engine. The new option **Target reads strings the standard way** writes their backslashes as they are.
- **CSV and TSV export:** formula protection also covers text after a `,` or `;`, which a spreadsheet with another list separator would split into its own cell.
- **Rename on Snowflake:** views, functions and procedures that name the renamed object are listed for you to fix by hand instead of being re-created, so they keep their owner, `EXECUTE AS` and `SECURE`.

## [0.1.9] - 2026-10-09

### New
- **Rename with impact:** **Rename…** in the explorer changes the name of a table, view, routine, column, index or schema and, in the same script, rewrites the views, procedures, functions and triggers that use it. Before running, it shows what the engine updates by itself, what gets rewritten and what needs a manual check (dynamic SQL, unreadable code), together with the full script. It runs in a transaction where the engine allows it. It is available in every engine that can rename something; each one's limits are in `docs/engine-support.md`.
- **Modify a table:** **Modify…** opens the designer on an existing table and builds the engine's `ALTER`. It keeps what the designer doesn't show (CHECKs, index options, the order of the key columns) and recreates the views and triggers that depend on the table. Renaming a column there goes through the impact review; on production connections it asks you to type the table name before running.
- **Per-query history:** the **History** bar follows the active tab, like a timeline: versions of the saved query with differences and restore, its runs and, in project files, its git commits.
- **Navigation in the editor:** Cmd/Ctrl+click on a table, view or routine opens its structure or definition, and **Show in explorer** locates it in the tree. Tables and columns that don't exist are flagged before running.
- **Query parameters:** `:name` and `?` are asked for when running, and the last value is remembered.
- **Snippets** per engine (for example, `sel` + Tab) and a right-click menu in the editor.
- **Selection totals:** selecting cells in the grid shows count, sum, average, minimum and maximum.
- **Scheduled tasks:** scripts, exports, schema comparison, backups, **Document the database** and **Send an email** (SMTP) that run with DBine closed, through the system scheduler. With notifications per task and a run history. Anything that changes data is approved explicitly.
- **Code quality:** per-engine rules in the editor and **View problems**.
- **Document the database:** a data dictionary in HTML or Markdown, with a diagram, estimated rows and comments on views and routines. Estimated rows and comments come from the engine's metadata, without reading tables or using quota on cloud engines.
- **Design query:** a visual query builder.
- **Copy a subset** of data, with masking.
- **Optimize query:** rewrites, suggested indexes, AI alternatives and a measured comparison. AI alternatives are validated against the database's estimated plan before they are shown.
- **Health check** of a database, in every engine, with its own checks in SQL Server, the PostgreSQL family, the MySQL family, Oracle, SAP HANA, Firebird, ClickHouse, Snowflake, BigQuery, Databricks and ODBC profiles.
- **Search in database:** object names, view and routine code, and column names (with their table and type).
- **Generate test data** for a table.
- **Database properties** and advanced options when creating a database, in tabs and per engine, with a script preview.
- **JSON tree view** of results, with editing, and **Add row** / **Add document** in the Data tab and in the grid.
- **New brand:** the logotype with the halo.

### Improvements
- The connection color shows as a stripe on the edge of the row, and the dot only indicates the state (green connected, red disconnected).

### Fixes
- Schema comparison is no longer cancelled by explorer reads, and SQL Server reconnects.
- Connection rows without a color line up with those that have one.
- Dragging tables into the query builder works on macOS.
- SQL Server properties: long file names no longer overflow the dialog, and the "ANSI and security options" tab is translated.
- The editor no longer flags the columns of an aliased subquery as unknown.

### Already available
- **Run a query on several databases at once:** you pick one or more databases of a connection, and the results are joined with a column that shows each row's database. It arrived in 0.1.4. See `docs/multi-database-queries.md`.

## [0.1.8] - 2026-10-06

### New
- **PostgreSQL behind gateways that only accept the simple protocol:** the connection has a new option, **Query protocol**: Automatic or Simple protocol only. It is meant for gateways that reject the extended protocol with error 0A000. In that mode, anything that needs the extended protocol shows a clear message instead of failing.

### Fixes
- **New query with the New connection tab open** failed with "FOREIGN KEY constraint failed". Now the query opens on the last connection you had open, or asks you to pick a database in the explorer.

## [0.1.7] - 2026-10-05

### Fixes
- **Compare data with identity columns:** syncing rows into a SQL Server table with an `IDENTITY` column failed with "Cannot insert explicit value for identity column". Now DBine turns on `IDENTITY_INSERT` only while it inserts those rows.
- In PostgreSQL, after copying rows with their ids, the sequence advances so the next insert doesn't collide with a copied id.

## [0.1.6] - 2026-10-04

### New
- **Processes in the Monitor:** next to the dashboard, the **Processes** tab lists the server's sessions and running queries, with filters. From there you can cancel a query or end a session. Available in every engine that exposes it: SQL Server, PostgreSQL, MySQL, Oracle, MongoDB, Redis and most of the others.
- **Windows authentication in SQL Server:** with the current user (SSPI on Windows, Kerberos on macOS and Linux) or with a domain user and password, also from Mac and Linux.
- **Kerberos in MongoDB.**

### Improvements
- In ODBC, the connection's extra attributes replace those of the template.
- The AI assistant has its own icon and is no longer confused with **Format**.
- The queries the assistant makes are shown translated in every language.
- Anonymous telemetry also counts the use of the assistant, the MCP server, syncs, migrations and multi-database queries. Never names, queries or data; it is turned off in Settings › General.

## [0.1.5] - 2026-10-03

### New
- **The AI assistant reads your database, with your approval:** with a local model it can query the structure and index usage of the connection (for example, "analyze the indexes and tell me which one is redundant"). Before reading rows or running a query it shows you the exact SQL and the database, with Approve or Reject. It never changes data or structure.

### Improvements
- **Stop** cuts the assistant's answer at any time and **New conversation** is always available.
- The chat's "structure" option is no longer needed: the assistant asks for the details when it needs them.
- The text cursor appears where you can select or type.

## [0.1.4] - 2026-10-03

### New
- **Projects:** Git repositories of SQL linked to your connections, from the second icon in the sidebar. File tree, active database or environments (dev/qa/prod) without credentials in the repo, changes with diff, commit, pull and push. Each database shows its linked projects in the Explorer.
- **Run a query on several databases at once:** the same query on several databases of a connection, with the results together and a column that shows the database.
- **DBine updates itself:** it downloads the new version, verifies its signature and restarts (it asks first if there are background tasks). 0.1.4 is installed by hand for the last time. On Linux it works with the AppImage; with .deb/.rpm it still offers the download.
- **Disable and enable indexes** from the explorer and the Indexes tab, in the engines that allow it (SQL Server, MySQL, MariaDB, TiDB, Oracle, Firebird, CockroachDB, MongoDB…).
- **Cell selection in the grid:** a block (by dragging, Shift+click or Shift+arrows) to copy it, or skipped cells and rows with Cmd/Ctrl+click.
- **Schema comparison:** it can drop an element on the left, on the right or on both sides, and before running it shows what depends on it.

### Improvements
- **AI assistant:** recommends a larger built-in model according to your computer's memory, knows the particularities of each dialect, retries if it refuses to answer and keeps the conversation history in a panel.
- The Tasks panel has **Remove finished** at the top and closes with Escape or a click outside.
- Azure SQL Database (also Hyperscale): connected to master, it lists all the server's databases.
- CockroachDB: indexes show as BTREE and GIN, as in PostgreSQL.
- The AI chat text can be selected and copied.

### Fixes
- The query bar no longer falls apart when the AI panel opens.
- libSQL schema sync no longer fails because of a `PRAGMA` statement the server rejects.

## [0.1.3] - 2026-10-02

### New
- **Several windows** in the same instance: **New window** from the Dock, the taskbar, File › New window or Cmd/Ctrl+Shift+N. Connections, saved queries and settings are shared between windows.
- **Background tasks:** long operations (syncing schemas or data, backups, generating scripts, importing, exporting, cloning tables, dropping objects) can keep running in the background. The Tasks panel shows progress, elapsed time, estimated remaining time and Cancel, and notifies you when done. When closing the application with tasks running, it asks for confirmation before cancelling them.
- **Index usage** in every engine that reports it: PK and FK keys on the columns, an Indexes folder, percentage of reads per index with a color according to seeks and scans, and dropping an index from the explorer.
- **View dependencies…:** what depends on a table, column, view or routine.

### Improvements
- Data sync applies each side in a single transaction.
- SQL autocompletion after "schema." and "table.".
- Schema comparison syncs comments, has reversible arrows and a resizable list.

### Fixes
- Schema sync drops duplicate foreign keys one by one, and in SQL Server it safely changes a table's clustered index.

## [0.1.2] - 2026-10-01

### New
- **Script execution like each engine's own tool:** statement by statement, with `GO` / `GO N`, `DELIMITER`, `/` and `SET TERM`. A **Continue on error** option, live ordered messages, errors with code and line, and running the statement at the cursor.
- **Auto/Manual transactions** with Commit and Roll back, and confirmation before an UPDATE or DELETE without WHERE.
- **Schemas:** create and drop schemas with owner and permissions; empty schemas show up in the explorer.
- **New version notice:** DBine tells you when there is a new version, on startup and from Help › Check for updates….
- Reorder connections and folders by dragging.
- Delete rows from the data grid and save the changes with Cmd/Ctrl+S.

### Improvements
- Cancelling a query keeps the session.

### Fixes
- The Solr driver was republished (it shares code with the Elasticsearch one).

## [0.1.1] - 2026-09-30

### New
- **Anonymous telemetry**, on by default, with a notice the first time. It is turned off in Settings or with `DO_NOT_TRACK` / `DBINE_TELEMETRY=0`.
- PostgreSQL: identity options (identity columns) when designing tables.

### Improvements
- Oracle: definitions include indexes.
- Full definition tab, with clearer migration error messages.
- Schema comparison keeps the rows and syncs in a single step.
- The data comparison tab remembers your selections.
- PostgreSQL and Oracle drivers updated to 0.1.2.

## [0.1.0] - 2026-09-30

### New
- First version of DBine, with installers for Windows, macOS (Apple Silicon and Intel) and Linux. Each engine's drivers, except SQLite, are downloaded the first time you connect.
