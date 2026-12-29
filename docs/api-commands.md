# Tauri commands: design, scripts, import and databases

Contract between the backend (`src-tauri/src/commands/`) and the UI. All
commands take a single `args` object with snake_case fields, like the rest of
the API (`web/src/api/client.ts`). The Rust types are in
`crates/dbine-driver/src/schema.rs`.

## Driver data (`list_drivers`)

Each driver includes, besides what it already reported:

- `capabilities`: `{ create_database, drop_database, foreign_keys, monitor }`
- `designer`: `DesignerSpec | null`. What the designer creates, its data types
  and its own options.
- `create_templates`: `[{ kind, label, template }]`. In the text, `{schema}` and
  `{name}` are replaced by the UI.
- `script_separator`: text that goes between objects in a script (`GO`, `/` or `""`).
- `vector_is_key`: `boolean`. `true` when the engine keys each row by its vector
  (Ahnlich): the grid then edits and deletes by a vector `key` column, sent as
  its numbers and matched on their exact `float32` values, and data compare
  takes it as the default key. It is `false` for every other engine, where a
  vector in a primary key can't identify the row.
- `supports_cell_value`: `boolean`. The value viewer reads a value the grid
  cut whole by its row's key (`cell_value`, below).
- `writes_binary_hex`: `boolean`. `update_script` / `insert_script` write a
  whole `0x…` value into a binary column as those bytes ("Cargar desde
  archivo…" on a binary column).
- `on_connect`: `[{ id, inputs: [{ key, kind, default }] }] | null`. The "On
  connect" templates ([`connections.md`](connections.md#on-connect)); `null`:
  the engine keeps no session, so it has no setup. `kind` is `text`, `name`,
  `names`, `variable`, `number` or `bool`.

## On connect ([`connections.md`](connections.md#on-connect))

The setup is two connection options: `on_connect` (the text, with
`${NAME}`) and `on_connect_vars` (JSON, by variable: `{ "from": "keychain" }`,
`{ "from": "ask" }`, `{ "from": "env", "name": "VAR" }` or
`{ "from": "source" }`, whose definition is the `secret_sources` entry
`on_connect.NAME`). `save_connection` and `test_connection` take a value
typed for a keychain variable as the option `on_connect.NAME`. It's moved
to the keychain item `on_connect:<id>` and never saved in the config.

- `render_on_connect_template({ driver, id, inputs, read_only })` → `string`:
  a template's text with the form's inputs, quoted by the driver.
- `check_on_connect({ driver, text })` → `{ variables, error }`: the
  variables the text uses, and why it can't run (a placeholder in quotes…).
- `approve_on_connect({ connection_id, text, vars })`: confirms a setup that
  came from outside, bound to that exact text and those variables.
- `set_on_connect_values({ connection_id, values })`: values for the "ask"
  variables, kept in memory until disconnecting.

Connecting (and any command that opens a session) can fail with
`on_connect_approval` (`on_connect`: `{ connection_id, connection_name,
text, vars }`) or `on_connect_values` (`ask`: `{ connection_id,
connection_name, names }`). The UI answers them and retries. Their messages,
which MCP and the phone get, never carry the text.

## Structure and DDL

| Command | args | Returns |
|---|---|---|
| `database_schema` | `{ connection_id, database }` | `TableSchema[]` |
| `table_ddl` | `{ connection_id, table: TableSchema, parts: DdlParts }` | `string` |
| `insert_script` | `{ connection_id, target: ObjectRef, columns: string[], rows: Cell[][] }` | `string` |
| `update_script` | `{ connection_id, target: ObjectRef, changes: [{ key: [[col, value]], set: [[col, value]], binary?: string[] }], inserts?, insert_binary?: string[][], deletes?, types? }` | `string` |
| `lookup_rows` | `{ connection_id, database, table: ObjectRef, key_columns, label_column?, search?, limit? }` | `LookupRow[] \| null` |
| `delete_preview` | `{ preview_id, connection_id, database, target: ObjectRef, keys, types?, tables?: TableSchema[] }` | `DeletePreview` |

`DdlParts` is `{ drop, if_exists, create, indexes, foreign_keys }`, all booleans.

`update_script` turns the cells edited in the grid into engine code:
`UPDATE … WHERE <key>` in SQL, `updateOne` in MongoDB, etc. How it works:

- `key` identifies the row: its primary key or, if the table has none, all the
  columns with their original value.
- `set` carries the new values.
- In an engine with `vector_is_key` (see `list_drivers`), a `key` value can be
  a list of numbers: the vector that identifies the entry.
- A MongoDB compound `_id` goes as the document itself, the row's exact key
  the `find` gave in `StatementResult.row_keys` (Extended JSON), never as
  the cell's text; a `$` or dotted name in a key, and an empty key, are
  refused.
- `binary` lists the columns of `set` whose value is a file loaded as bytes
  (a whole `0x…`, maybe empty), and `insert_binary[i]` those of
  `inserts[i]`: the driver writes them as bytes whatever the column's type
  says. Left out, or from an older host: the driver's own rule.
- DBine only generates the code: it appends it to the query or opens it in a
  new one, and the user decides whether to run it.
- An engine that can't update rows returns `bad_request` with the reason.

`lookup_rows` lists the rows a foreign key can point to, for the cell
editor's list. Each `LookupRow` is `{ key: Cell[], label?: string }`: the key's
values in `key_columns` order and the label column's value as text.

- Up to 50 rows, ordered by the key.
- `search` is a case-insensitive contains on the label column; without a label
  column it is ignored.
- `null` where the engine (or its driver host) has no lookup: the editor then
  shows no list.
- A read on the metadata session, with a 15 s limit.

`delete_preview` says what deleting the grid's marked rows takes with it
(docs/delete-preview.md), before anything runs. `keys` are the rows as
`update_script`'s `deletes`; `tables` the database's tables with their keys
when the UI already has them (otherwise they are read). It returns
`{ supported, enforced, items: ImpactNode[], blocking, partial }`, where each
`ImpactNode` is `{ table: ObjectRef, constraint, columns, ref_columns,
action: "cascade" | "set_null" | "set_default" | "block", rows, error,
repeated, truncated, children }`.

- `supported: false` where the engine doesn't enforce foreign keys
  (`Capabilities::enforced_foreign_keys`) or its delete can't be matched.
- `enforced: false` where the connection has them off (SQLite's `PRAGMA
  foreign_keys`, MySQL's `foreign_key_checks`).
- `partial` is the first limit hit: `depth`, `nodes`, `time` or `failed`.
- Only `SELECT COUNT(*)` reads, on a read-only session of its own,
  `delete-preview:<preview_id>`: `cancel_query` with that id stops it.

## Charts over the whole result (`chart_aggregate`)

| Command | args | Returns |
|---|---|---|
| `chart_aggregate` | `{ chart_id, connection_id, database, query, chart: ChartKind }` | `ChartAggregate` |

- `chart` is `{ kind: "group", x, split, measures: [{ column, func }], max_groups }`
  (`func`: `count`, `sum`, `avg`, `min`, `max`; `column: null` is `COUNT(*)`),
  `{ kind: "histogram", column, bins }` or `{ kind: "box", column, by, max_groups }`.
- The answer: `{ categories, series: [{ measure, split, values }], boxes,
  histogram: { edges, counts, nulls, non_numeric }, method: "server" | "client",
  rows_scanned, rows_capped, groups_truncated }`. NULL categories and split
  values are `null`.
- It runs on a read-only session of its own, `chart:<chart_id>`;
  `cancel_query` with that `session_id` stops it (`cancelled`). Which engines
  group on the server: [engine-support.md](engine-support.md#chart-aggregation-over-the-whole-result).

## Pivot table over the whole result (`pivot_aggregate`)

| Command | args | Returns |
|---|---|---|
| `pivot_aggregate` | `{ pivot_id, connection_id, database, notebook_tab, query, keys, measures }` | `PivotGroups` |

- `keys` are the pivot's fields, row fields first, then column fields (at
  most 8, none twice). `measures` are `[{ column, func }]` as in
  `chart_aggregate` (at most 16); the UI asks an average as `sum` and
  `count` and divides them itself, so totals merge exactly.
- The answer: `{ groups: [{ keys, n, values }], method: "server" | "client",
  rows_scanned, rows_capped, groups_truncated }`, the raw groups by every key
  (NULL keys and values are `null`), at most 100,000 of them.
- The keys map onto the grouped read's spec: key 0 is `x`, key 1 `split`,
  the rest `more` (`dbine_g2`, `dbine_g3`… in the `GROUP BY`).
- A driver host published before `more` existed ignores it and clamps the
  groups to 10,000. The command probes the statement the host builds (text
  only, nothing runs): when the extra keys don't change it, the pivot groups
  in DBine instead; when the limit is 10,000, a cut there is reported as
  `groups_truncated`.
- `notebook_tab`: a DataFrame SQL cell's pivot, grouped by DuckDB on that
  notebook tab's session over the tables its last run read.
- It runs on a read-only session of its own, `pivot:<pivot_id>`;
  `cancel_query` with that `session_id` stops it (`cancelled`); a notebook
  cell's, with `nbx:<tab>`. Which engines group on the server:
  [engine-support.md](engine-support.md#result-pivot-table).

## Value viewer (`cell_value`, `read_value_file`)

| Command | args | Returns |
|---|---|---|
| `cell_value` | `{ request_id, connection_id, database, table: ObjectRef, key: [[col, value]], column, types: ResultColumn[], max_bytes }` | `CellValue` |
| `read_value_file` | `{ path, as_bytes }` | `{ value, size }` |

- `cell_value` reads one cell whole by its row's key (`Session::cell_value`),
  for drivers whose `supports_cell_value` is set (see `list_drivers`). `key`
  is the row's primary key, `_id` or a unique key, with the values as the
  grid has them; `types` (optional) are the result's columns, for typed key
  literals.
- The answer: `{ value, found, truncated }`. `value` is as the grid gives it
  (binary as `0x…`), whole up to `max_bytes`; past it, `truncated` is true
  and a binary's hex ends in `…`. `found: false`: no row has that key any
  more. A key that matches more than one row is an `sql` error.
- `max_bytes` is clamped to 1–128 MiB (the setting's default is 64 MiB); a
  missing key or column is `bad_request`.
- It runs on a read-only session of its own, `cell:<request_id>`, closed
  afterwards; `cancel_query` with that `session_id` stops it (`cancelled`).
- `read_value_file` reads a file to load into a cell ("Cargar desde
  archivo…"): `as_bytes` gives `0x` plus uppercase hex (the grid's form for
  binary, which change scripts write as bytes where the driver's
  `writes_binary_hex` is set), otherwise its UTF-8 text (`bad_request` when
  it isn't UTF-8). Files up to 16 MiB; a larger one, or a path that isn't a
  file, is `bad_request`.

## Table data with filters (`filtered_browse_query`)

| Command | args | Returns |
|---|---|---|
| `filtered_browse_query` | `{ connection_id, database, object: ObjectRef, limit, filters: ColumnFilter[] }` | `{ query, server_side, reason }` |

It is the filter row that appears under the grid headers, in a table's data
view. `ColumnFilter` is `{ column, op, values, sql }`:

- `op` is one of these:
  - comparisons: `eq`, `ne`, `gt`, `ge`, `lt`, `le`;
  - text: `contains`, `not_contains`, `starts_with`, `ends_with`;
  - nulls and empties: `is_null`, `not_null`, `is_empty`, `not_empty`;
  - lists: `in`, `not_in`;
  - booleans: `is_true`, `is_false`, `true_or_null`, `false_or_null`;
  - hand-written SQL: `sql` (the whole condition) and `sql_right` (what follows
    the column).
- `values` carries the values with their type: numbers travel as numbers.
- Filters are combined with AND.

The driver adds the filters to its own browse query
(`Driver::filtered_browse`): a `WHERE` in SQL and CQL, the filter document in
Mongo, etc. If it can't, it returns `server_side: false` together with the
unfiltered query and the reason. In that case the UI filters the rows already
loaded and says so in the filter bar.

What is typed in each column's filter box:

| Typed | Means |
|---|---|
| `text` | contains (text); equals (numbers and booleans) |
| `=x`, `<>x`, `!=x`, `>x`, `>=x`, `<x`, `<=x` | comparison |
| `1,2,3` or `=a,b` | any of those values |
| `!x`, `^x`, `x$` | does not contain, starts with, ends with |
| `NULL`, `NOT NULL`, `EMPTY`, `NOT EMPTY` | nulls and empties |
| `2024-05-01` on a date | that whole day |
| `true` / `false`, `1` / `0`, `sí` / `no` on a boolean | true or false |

Each column's ⋮ menu offers the same operations according to its type, plus
"Filter multiple values…" and the two SQL conditions.

## Import connections from other tools

| Command | args | Returns |
|---|---|---|
| `import_connections_detect` | — | `{ [source]: path \| null }`: where each tool is on this machine |
| `import_connections_scan` | `{ source, path?, text? }` | `{ path, items, warnings }` |
| `import_connections_apply` | `{ source, path?, text?, keys, passwords }` | `{ imported, folders, failed: [name, reason][] }` |

`source` is one of `dbeaver`, `dbgate`, `datagrip`, `azure_data_studio`,
`ssms`, `url` or `docker`. With `url`, what is read is `text`, with one connection per
line. With `docker`, the running containers (`docker`, or `podman`, `ps` and
`container inspect`): `path` is the CLI and context that answered, each item's
`key` and `name` are the container's name, `source_kind` its image and
`folder` is `Docker`; `existing` names a saved connection with the same
engine, host and port. Without the CLI, or with its daemon stopped, `scan`
fails with a message that says which ([docker-detection.md](docker-detection.md)). The paths below are the macOS ones; on Windows they are under `%APPDATA%`
and on Linux under `~/.config`.

| Tool | What is read | Passwords |
|---|---|---|
| DBeaver | The `.dbeaver/data-sources*.json` of each project in the workspace (`~/Library/DBeaverData/workspace6`). Projects other than `General` become a folder. | Yes: `credentials-config.json`, encrypted with DBeaver's fixed key |
| DbGate | `~/.dbgate/connections.jsonl`, without the unsaved connections | Yes: `crypt:…`, with the key from `~/.dbgate/.key` |
| DataGrip / JetBrains | The global ones (`JetBrains/<IDE><version>/options/dataSources.xml`) and those of each IDE's recent projects (`.idea/dataSources.xml`), without duplicates. The user comes from `dataSources.local.xml`. | Yes, from the system keychain (`IntelliJ Platform DB — <uuid>`), only on import; the system may ask for permission |
| Azure Data Studio | `azuredatastudio/User/settings.json` (JSON with comments): `datasource.connections` and the groups as folders | No: they stay in its own store and are asked for on connect |
| SSMS | The registered servers (`Microsoft/SQL Server Management Studio/<version>/RegSrvr.xml`) or an exported `.regsrvr`, with their groups and colors | No: they are protected by the Windows account |
| URL | `postgres://…`, `mysql://…`, `mongodb+srv://…`, `redis(s)://…`, `sqlserver://…`, `jdbc:…`, `Server=…;Database=…` or the path of a SQLite or DuckDB file | The ones the URL carries |
| Docker | `docker ps -q`, `docker container inspect` and `docker context inspect` (Podman's CLI when there's no Docker) | Yes: from the variables the image documents (`POSTGRES_PASSWORD`, `MYSQL_ROOT_PASSWORD`…) |

How it imports:

- **Passwords:** they never reach the UI. `scan` only reports:
  - `has_secret`, whether the connection carries one;
  - `keychain`, whether it is in the other tool's keychain.

  `apply` rereads the source and passes them straight to DBine's keychain.
  With `passwords: false`, or if there are none, they are asked for on connect.
- **Folders:** existing ones with the same name are reused.
- **Duplicate connections:** `existing` warns if there is already one with the
  same engine, host, port, database and user. The UI doesn't mark them by
  default.
- **What isn't imported:**
  - the SSH tunnel;
  - Windows integrated authentication, IAM or Entra ID with MFA;
  - engines without a driver in DBine or configured with cloud credentials:
    BigQuery, Spanner, Athena, Databricks, DynamoDB, Cosmos DB and Azure Data
    Explorer.

  What is imported without any of that data is reported in `notes`; what can't
  be imported comes back in `unsupported`.
- **First start:** if any tool has connections to import, the app offers it
  once. The answer is stored in the preference `import.suggested`, which
  travels with sync.

## Compare schemas

How it works from the UI: `docs/schema-compare.md`.

| Command | args | Returns |
|---|---|---|
| `schema_compare_load` | `{ connection_id, database, schemas? }` | `{ driver, tables: TableSchema[], objects: CodeObject[], warnings, engine_version? }` |
| `schema_compare_load_side` | `{ side: { type: "live", connection_id, database, schemas } \| { type: "snapshot", path } \| { type: "folder", path } \| { type: "git", project_id, rev, path } }` | `{ driver, tables, objects, scope?, warnings, origin: { kind, label, driver, database, path?, commit?, taken_at?, app_version?, engine_version?, managed } }` |
| `schema_snapshot_save` | `{ path, source: { from: "live", connection_id, database, schemas } \| { from: "model", model: DbModel, database, engine_version?, scope?, managed } }` | `{ path, tables, objects, warnings }` |
| `schema_compare` | `{ left: DbModel, right: DbModel, options: { ignore_case, ignore_schema, ignore_comments } }` | `{ tables: TableDiff[], objects: ObjectDiff[] }` |
| `schema_compare_report` | `{ path, format: "html" \| "markdown", left: DbModel, right: DbModel, left_origin, right_origin, options, warnings, labels }` | `{ path, added, removed, changed }`: the differences as a self-contained HTML page (no external resource, no script, every text escaped) or Markdown, each object with its DDL diff (`-` left, `+` right); `labels` are the UI's `compare:report.*` texts |
| `schema_compare_ai_renames` | `{ left: DbModel, right: DbModel, options, asker: { provider, model, ui_language, run_id }, connections, company_snapshot?, file_side? }` | `RenameHint[]` from the AI (names and types only) |
| `schema_compare_convert` | `{ from_driver, to_driver, tables, target_schema }` | `{ tables, warnings }` |
| `schema_sync_script` | `{ connection_id, tables: TableChange[], objects: ObjectChange[], views: CodeObject[] }` | `{ statements, warnings }` |
| `schema_sync_run` | `{ connection_id, database, statements, run_id, atomic? }` | `{ done, failed: [index, error] \| null, rolled_back }` |

A side other than a live database is a schema snapshot, a
`*.dbine-schema.json` file: `{ format: "dbine-schema", version: 1, driver,
engine_version?, database, schemas, taken_at, app_version, scope, managed?,
warnings?, files?, model: DbModel }`. It's pretty JSON with a fixed key order
and sorted lists, so git diffs stay readable, and it holds the schema only,
never data or credentials. Reading it is capped at 256 MiB, it's validated
strictly, and a newer `version` is refused. A scripts folder is recognized by
its `model.dbine-schema.json`, whose `files: [{ path, sha256, order, object? }]`
are checked: a script whose hash differs (BOM and CRLF don't count) or that's
missing comes back as a warning. A `git` side reads a snapshot, or a folder's
`model.dbine-schema.json` and its scripts, at a revision of a project: a
commit hash, a branch, a tag or `HEAD` (`""` is `HEAD`). The revision's text
is checked, then `git check-ref-format`, then it's resolved with `git
rev-parse --verify --end-of-options`; `origin.commit` is the full hash.
`scope` is `{ schemas, kinds, objects }`, each
`"all"` or a list (`objects` as `{ schema, kind, name }`): `schema_compare`
leaves out whatever lies outside either side's scope, so it's neither added
nor removed. `company_snapshot: true` in `schema_compare_ai_renames` applies
the company's AI policy to a side taken from a DBine Enterprise connection
(the snapshot's `managed`, which the generator sets from the saved
connection). `file_side: true` says a side is a file at all: since a file's
`managed` can be edited away, while a signed-in Enterprise profile forbids the
AI every file side is refused too. `ai_chat` and `ai_fix_error` take
`file_side` and `company_snapshot` in their `context` for the same rule (the
editor's text is a Compare sync script built from a file side), and a scoped
model in `schema_compare_ai_renames` counts as a file side whatever
`file_side` says. A side's listed scripts are hashed as
they're read and only their digests kept, at most 256 MiB in all per side; a
link that leads out of the folder counts as missing.

The types:

- `DbModel` is `{ driver, tables, objects, scope? }`.
- `CodeObject` is `{ kind, schema, name, definition }`: views, materialized
  views, procedures, functions and triggers, with their code.
- `schema_compare` is pure, with no connection. The UI calls it again on its
  copies after every change passed from one side to the other.
- `TableDiff` has:
  - `key`;
  - `left` and `right`, indexes into each model or `null`;
  - `status`: `equal`, `changed`, `only_left` or `only_right`;
  - `columns`, `indexes` and `foreign_keys`, as `ItemDiff[]`;
  - `primary_key`, a status;
  - `fields`: the table properties that differ.
- `schema_compare` also returns `renames`: `RenameHint[]`, each `{ kind:
  "column" | "table", table, left, right, by }`. `by` is `shape`, `name`,
  `columns` or `ai`. These are pairs on one side only that are probably the
  same thing renamed.
- `ItemDiff` has `name`, `left`, `right`, `status` and `fields`. `fields` lists
  what differs: `type`, `nullable`, `default`, `auto_increment`, `comment`,
  `columns`, `unique`, `kind`, `filter`, `on_delete`, `on_update`.
- `TableChange` is one of:
  - `{ op: "create", table }`;
  - `{ op: "drop", table }`;
  - `{ op: "alter", old, new }`.
- `ObjectChange` is `{ op: "create" | "drop" | "replace", object }`.
- `views` are the target's views as they will end up. Those that use tables
  whose columns change type or are dropped are added to the script
  automatically: they are dropped before and recreated after.

The script is built by the target's driver (`Driver::sync_script`). SQL engines
use the common planner `dbine_driver::alter::sync_script` with their
`AlterStyle`. Engines that can't apply changes have `supports_schema_sync: false`
in `list_drivers`, and the UI disables "Sync" with the reason.

`schema_sync_run`:

- Rejects read-only connections.
- Uses its own session (`sync:<run_id>`), which `cancel_query` can cut.
- Runs each statement separately and stops at the first one that fails.
- With `atomic: true`, if the driver has manual transactions and its
  `RenameSpec` says `transactional`, it runs everything in one transaction: it
  commits at the end and rolls back on an error or a cancellation
  (`rolled_back: true`). In all other cases `atomic` changes nothing.

## Saved diagrams ([`er-diagram.md`](er-diagram.md))

| Command | args | Returns |
|---|---|---|
| `list_saved_diagrams` | `{ connection_id, database }` | `SavedDiagram[]`, by name (ignoring case), then id |
| `get_saved_diagram` | `{ id }` | `SavedDiagram`; `not_found` when it no longer exists |
| `save_saved_diagram` | `{ diagram: SavedDiagram }` | the saved `SavedDiagram`: an empty `id` creates one; any other updates it (`created_at` stays), and one that no longer exists is `not_found`, never created again |
| `save_saved_diagram_layout` | `{ id, layout, expected_updated_at }` | `{ diagram, written }`: the layout alone, of a diagram that still exists and wasn't saved since `expected_updated_at` (`null`: whatever is stored). Saved elsewhere since: `written` is false and `diagram` is the stored one. Gone: `not_found`; nothing is inserted |
| `rename_saved_diagram` | `{ id, name }` | the renamed `SavedDiagram` |
| `duplicate_saved_diagram` | `{ id, name }` | the copy: the same `layout` under a new id |
| `delete_saved_diagram` | `{ id }` | nothing; the database is never touched |

A `SavedDiagram` is `{ id, connection_id, database, name, layout, created_at,
updated_at }`. `layout` is the UI's own document, `{ version: 1, tables:
[{ schema, name }] | null, positions: [{ schema, name, x, y }], view: { k, x,
y } | null, notes: [{ schema, name, text }] }`: the tables it shows (`null`
for every table of the database), each card's position, the zoom and pan,
and a note per table. The backend never reads it: a save only checks that it
is a JSON object (or `null`, a damaged one saved again) of at most 4 MiB
serialized, and that the name isn't empty. A stored layout that can't be
parsed is returned as `null`. Saves and renames notify `state-changed` with
kind `diagram`, and so does a purge of a company's data (with no id): open
diagram tabs read their list again, and a tab whose diagram is gone closes.
A tab's autosave goes through `save_saved_diagram_layout`, so a save that
lands after a delete or a purge never brings the diagram back, and one from a
window or device with an older copy doesn't overwrite a newer one.

## Rename with impact

How it works from the UI: [`rename.md`](rename.md). What each driver offers
arrives in `list_drivers` as `rename` (a `RenameSpec` or `null`).

| Command | args | Returns |
|---|---|---|
| `rename_impact` | `{ connection_id, database, target: RenameTarget, new_name, keep_view_columns? }` | `RenameImpact` |
| `rename_script` | `{ connection_id, database, request: RenameRequest, rewrites: { object: CodeObject, schemabound }[] }` | `{ statements, warnings }` |

The script runs with `schema_sync_run` and `atomic: true`.

- `RenameTarget` is one of `{ what: "object", object, parent? }`,
  `{ what: "column", table, column }`, `{ what: "index", table, index }`,
  `{ what: "constraint", table, constraint }` or
  `{ what: "schema", database?, schema }`.
- `RenameRequest` is `{ target, new_name, table?, definition? }`; `table` and
  `definition` come from `RenameImpact`.
- `RenameImpact` has `items` (`{ dependent, action, original }`),
  `scanned`, `unreadable`, `note`, `spec_note`, `collides`, `quoted_name`,
  `atomic`, `definition` and `table`.
- `action` is one of:
  - `{ kind: "engine" }`: a key, an index or a check;
  - `{ kind: "tracked" }`: an object the engine follows by itself;
  - `{ kind: "manual", reason, unresolved? }`, with `reason` `dynamic`,
    `unreadable`, `not_rewritten` or `no_match`;
  - `{ kind: "rewrite", object, edits, unresolved, schemabound, default_selected }`.
- `edits` are `{ line, before, after }`; `unresolved` are
  `{ line, text, reason }`, with `reason` `in_string`, `qualified`,
  `other_schema`, `case`, `maybe_function`, `ambiguous_column` or
  `alias_named_like_schema`.
- `rename_impact` rejects an empty name or one equal to the current one, and
  the engines or objects the driver doesn't rename.
- `rename_script` is pure: it doesn't touch the server. It puts the driver's
  rename in the middle, with the dependents that get dropped (`drop_create` and
  the SCHEMABINDING ones) before and the rest after, ordered so that each one
  is created after what it uses.

## Databases

| Command | args | Returns |
|---|---|---|
| `create_database` | `{ connection_id, name, options? }` | `void` |
| `create_database_script` | `{ connection_id, name, options? }` | `string` |
| `create_database_choices` | `{ connection_id }` | `FieldChoices[]` |
| `drop_database` | `{ connection_id, name }` | `void` |
| `drop_objects` | `{ connection_id, database, objects: ObjectRef[] }` | `{ dropped: ObjectRef[], errors: [ObjectRef, string][] }` |

`options` is a `key` → value map with the engine's advanced options
(`DriverInfo.create_database_fields`); if it is missing or empty, the database
is created with just the name. `create_database_script` returns what
`create_database` would run (SQL, or the API call in BigQuery, Couchbase and
other HTTP engines) and fails if the name is empty. `create_database_choices`
returns the server's suggestions (`{ key, default, values }`) and an empty list
if it has none. If a step after creation fails, the error says the database was
created and which step it was. Details: [`create-databases.md`](create-databases.md).

`drop_objects` drops tables and collections with the driver's DDL (`table_ddl`
with `drop`). On SQL engines it also drops views, routines and triggers. It
works in passes, so an object that others depend on is dropped once those are
gone. It doesn't accept read-only connections. In the explorer it is used from
"Delete…" in an object's menu, or from "Delete N objects…" with several
selected (Cmd/Ctrl+click adds or removes, Shift+click takes a range); with
several, it asks to type «delete» to confirm.

## Server monitor

| Command | args | Returns |
|---|---|---|
| `monitor_snapshot` | `{ connection_id }` | `MonitorSnapshot` |
| `monitor_processes` | `{ connection_id }` | `ServerProcess[]` |
| `monitor_cancel_query` | `{ connection_id, id }` | nothing |
| `monitor_kill_session` | `{ connection_id, id }` | nothing |

`monitor_processes` is the [Processes](processes.md) list, only for drivers
with `capabilities.processes`; it polls through its own session
(`processes:<id>`) and, if the connection drops, the next call reconnects.
`monitor_cancel_query` (`capabilities.cancel_query`) stops another session's
statement and leaves it open; `monitor_kill_session` terminates it. The `id` is
the one `monitor_processes` reports. Neither has events or can be cancelled:
they are short calls. The interface hides them on read-only connections.

Only for drivers with `capabilities.monitor`. It uses the connection's own
session (`monitor:<id>`), so polling doesn't wait behind the explorer or a
running query; if the connection drops, the next call reconnects.

`MonitorSnapshot` = `{ metrics, tables, info, notes }`:

- `metrics`: `{ key, label, group, unit, value, max, counter }`. `unit` is
  `percent`, `bytes`, `count`, `millis` or `seconds`. If `counter` is `true`,
  the value is a total accumulated since the server started, and the UI shows
  the per-second rate between two readings.
- `tables`: `{ key, title, columns, rows }` (sessions, running queries, locks,
  databases and sizes, nodes…).
- `info`: `[label, value]` pairs (version, role, parameters).
- `notes`: what the engine can't report and why.

## Costly queries

| Command | args | Returns |
|---|---|---|
| `top_statements` | `{ connection_id, database?, period_ms?, order_by? }` | `TopView` |
| `top_statement_plan` | `{ connection_id, which }` | `StatementPlan` |
| `top_statement_script` | `{ connection_id, which, force }` | the script, as a string |

The [Costly queries](top-queries.md) view, only for drivers with
`capabilities.top_statements`. The three use their own session
(`top:<connection_id>`) on the database asked and, if the connection drops, the
next call reconnects. They have no events and can't be cancelled.

- `database`: omitted or empty, the whole server. `period_ms`: the last so many
  milliseconds; omitted, all the server has. `order_by`: `total` (default),
  `mean`, `cpu`, `reads` or `runs`.
- `TopView` = `{ source, support, notes, from, to, totals, compared, saved,
  statements }`. `totals`: a period was asked and there is no earlier snapshot
  yet. `compared`: there was a period before to compare with. `saved`: `false`
  when the snapshots are only in memory. Each statement has `worse`
  (`{ mean_ms, reads, plan_changed }`, or `null`).
- `which` = `{ statement, database?, plan? }`. `force: false` gives the script
  that releases the plan. No command runs the script.

## Estimated time of a query ([`query-editor.md`](query-editor.md#estimated-time))

| Command | args | Returns |
|---|---|---|
| `query_estimate` | `{ connectionId, database, sql }` | `QueryEstimate` |

`query_estimate` splits `sql` the way a run does for the connection's driver
and answers each statement's estimate from what DBine recorded. It is local:
it never contacts the server, and it has no events or cancellation.

`QueryEstimate` = `{ statements, total_ms, unknown }`:

- `statements`: one `StatementEta` per unit of the script, in order (the
  indices of `query-progress`'s `statement`): `{ start, end, line, ms,
  source, runs, engine_source }`. `start` and `end` are UTF-16 offsets in the
  `sql` sent. `ms` is `null` without an estimate and `0` for a client command
  (`DELIMITER //`). `source` is `history`, `similar` or `engine`; `runs` is how
  many runs it rests on (`0` when `engine` gives the plan's estimate), and
  `engine_source` names the view the engine's figure comes from.
- `total_ms`: the sum of the known statements, `null` when none is known.
- `unknown`: how many statements that run have no estimate.

Events, emitted by `execute_query` while an editor run goes on:

- `query-estimate` `{ session_id, estimate }`: at the run's start, and again
  when the engine's statistics filled some statements. The statistics are
  asked on the connection's Monitor session with a limit of 1.5 s, and never
  delay the run.
- `query-engine-progress` `{ session_id, statement, progress }`: while a
  statement runs, once it has run 3 s and then every 2 s.
  `progress` is `{ percent, remaining_ms, phase, source }` (any can be
  `null`), or `null` when the engine reports nothing for it. It is only
  emitted for drivers with `capabilities.statement_progress`.

Both stop when the run ends.
The statements' durations are recorded when each one ends (the
`statement_times` table: hashes, never SQL).

## Database script (generator and export)

`generate_script`:

- **args:**
  - `script_id`
  - `connection_id`
  - `database`
  - `objects: ObjectRef[]`
  - `options: { drop, if_exists, create, indexes, foreign_keys, definitions, data, data_limit: number | null }`
  - `path: string | null`
  - `target_driver: string | null`
  - `data_tables: ObjectRef[] | null`: with `options.data`, the tables whose
    rows are written (only those also in `objects`); `null` = every table. The
    progress `total` and the returned `rows` count only those tables.
  - `per_object: boolean` (default `false`): `path` is a folder, and each
    object goes to its own file (below).
- **Destination:**
  - with `path`, it writes the file and reports progress as it goes;
  - without `path`, it returns the text to open in the editor (with a size cap);
  - with `per_object`, one file per object in the folder `path`:
    `<schema>/<kind>/<name>.<ext>` (no schema level when there's none; the
    extension follows the script language), in the script's order, with
    each table's foreign keys in `<schema>/foreign_key/<table>.<ext>`. It
    also writes `model.dbine-schema.json` (the objects' model, with `files:
    [{ path, sha256, order, object }]`, the hashes taken with any BOM stripped
    and CRLF as LF) and `run-order.txt`. It's refused with `drop` or `data`,
    and in a non-empty folder without a DBine model. Files go to
    `<file>.dbine-new` and are renamed into place only when the run ends
    well, and never through a link at that name (a link there is replaced);
    a file DBine didn't write is never overwritten. Of the previous model's
    files that weren't written again, only those with the shape of DBine's
    scripts (`<schema>/<kind>/<name>.<ext>`) and the content it wrote (their
    hash) are deleted: the rest stay, and `notes` lists them. No header
    comment and no date go in, so an unchanged database gives the same
    files.
- **Returns:** `{ script: string | null, objects: number, rows: number, files?: number, notes?: string[] }`:
  with `per_object`, `files` is how many were written and `notes` what a
  single script says in its header comments (definitions that couldn't be
  read, conversion losses) and the previous run's files it kept.
- **Script order:**
  1. the DROPs, if requested;
  2. all the tables: CREATE and indexes;
  3. the definitions: views, routines and other objects, in the order they arrive;
  4. the data, if requested;
  5. the foreign keys, after the data, so the load doesn't fail because of a
     parent row that isn't there yet (or that was left out by the row cap);
  6. the triggers, at the end, so they don't fire while restoring the data.
- **Another engine:** with `target_driver` (a driver different from the
  database's) the tables are converted with `dbine-schema` and the target
  driver writes the DDL and the INSERTs. Views, routines and triggers are not
  converted: the script says so in a comment, along with the conversion's
  losses.
- **Progress:** event `script-progress` with `{ id, done, total, current }`.
- **Cancel:** `cancel_query` with `session_id = "script:<id>"`.

## File import

`preview_import_file`:

- **args:** `{ path, format, options: { delimiter, header, sheet } }`
- **`format`:** `auto | csv | csv_semicolon | tsv | json | json_lines | xlsx | xml`
- **Returns:** `{ format, columns: [{ name, inferred_type }], rows: Cell[][], sheets: string[] }`
  - `rows` carries the first 50 rows;
  - `inferred_type` is `integer | number | boolean | date | datetime | text`.

`import_file`:

- **args:**
  - `import_id`
  - `connection_id`
  - `database`
  - `path`
  - `format`
  - `options`
  - `target: ObjectRef`
  - `create_table: TableSchema | null`: creates it before importing;
  - `mapping: [{ source, target }]`
  - `batch: number`
  - `existing: insert | update | upsert | insert_new` (default `insert`):
    what to do with the rows whose key the table already has, for an
    existing table only (see below);
  - `key: string[]`: the target columns the rows are matched by (every
    choice but `insert`). Each must be among the mapped targets.
- **Returns:** `{ rows, inserted, updated, skipped, elapsed_ms, matched_by? }`.
  `rows` are the file's rows; `skipped` the ones left out (their key exists
  for `insert_new`, it doesn't for `update`); `matched_by` is `engine` or
  `lookup` (see below), absent for a plain insert.
- **Progress:** event `import-progress` with `{ id, rows, total?, phase,
  counts? }`: `phase` is `reading`, `inserting`, `checking` (the keys) or
  `writing`; `counts` (`{ inserted, updated, skipped }`) arrives while a
  lookup import writes.
- **Cancel:** `cancel_query` with `session_id = "import:<id>"`.

### Rows that already exist (matching by key)

Into an existing table, the dialog's "Rows that already exist" choice:

| Choice | `existing` | Rows whose key exists | The others |
|---|---|---|---|
| Insert all (the default) | `insert` | fail the import (the engine refuses the duplicate) | inserted |
| Update the existing ones | `update` | updated (every mapped column but the key) | skipped |
| Update and insert the new ones | `upsert` | updated | inserted |
| Insert only the new ones | `insert_new` | skipped, left as they are | inserted |

The key is the table's primary key by default; "Match by" also offers each
unique key (a partial one, with a filter, is left out) and "Columns I pick".
Every column of the key must be mapped from a file column, and `update`
needs one more mapped column; otherwise the dialog says what is missing and
doesn't start. A table with no primary key and no unique key only offers
"Insert all". A new table always inserts.

Before writing anything the file is read once to check the keys: a row
without a value in a key column, or two rows with the same key, stop the
import with the row numbers (which one would win would depend on the order
the engine applies them). Then, by engine
([engine-support.md](engine-support.md#import-into-an-existing-table-by-key)):

- **`engine`**: the engine writes by mode itself (`Session::write_rows` with
  the mode in `Driver::write_modes`). SQL engines bulk load the file into a
  staging table and apply set-based statements (`UPDATE … FROM/JOIN` or
  `MERGE … WHEN MATCHED`, then `INSERT … WHERE NOT EXISTS`) in one
  transaction: a failure leaves the table as it was. The counts are the
  engine's.
- **`lookup`**: elsewhere DBine looks each batch's keys up with the driver's
  own `IN` filter (`Driver::filtered_browse`), then sends the existing rows
  to the driver's update script and the new ones to its insert script, in
  one transaction per batch where the engine has them. The counts come from
  the lookup; numbers are compared by value, and a row the engine returned
  for a key no file value matched exactly (a case-insensitive collation, a
  padded `CHAR`) matches ignoring case and trailing spaces. A failed batch
  stops the import; the batches before it stay, and the message says how
  many rows they inserted and updated.

The summary shows "Inserted · Updated · Skipped"; the Tasks panel too.

## Run a script file (restore a dump)

`run_script_file`:

- **args:** `{ run_id, connection_id, database, path, continue_on_error }`
- **Returns:** `{ statements, errors: string[], elapsed_ms }`
- **How it reads it:** in parts, splitting the statements according to the driver (`GO` in SQL Server).
- **Progress:** event `script-run-progress` with `{ id, statements, bytes, total_bytes }`.
- **Cancel:** `cancel_query` with `session_id = "run:<id>"`.

## Backups

See [backups.md](backups.md). `list_drivers` carries `backup` (`BackupSpec` or
`null`) per driver.

- `backup_list` `{ connection_id, database }` → `{ copies, native, native_error }`:
  - `copies`: DBine's copies of that database. With an empty `database`, those
    of the whole connection.
  - `native`: the server's history, when the engine reports it.
  - `native_error`: the error reading the history. The copies are returned
    anyway.
- `backup_default_path` `{ connection_id, database }` → the suggested path for
  a new copy.
- `backup_copy` `{ backup_id, connection_id, database, objects, data, path }`
  → the saved copy (`BackupCopy`):
  - **Progress:** event `script-progress` with `id = backup_id`.
  - **Cancel:** `cancel_query` with `session_id = "script:<backup_id>"`.
- `backup_copy_delete` `{ id, delete_file }`: removes the copy from the list
  and, with `delete_file`, also deletes the file.
- `backup_script` `{ connection_id, action }` → the engine's script:
  - `action`: `{ action: "backup", database, options }`,
    `{ action: "restore", source, database, options }` or
    `{ action: "delete", source }`.
  - The UI runs it with `execute_query` in `script_database` (or in the tab's
    database), without saving it to the history.
- To restore a copy, `run_script_file` is used.

## Preferences

| Command | args | Returns |
|---|---|---|
| `list_settings` | — | `{ [key]: value }` |
| `set_setting` | `{ key, value }` | `void` |

- `value` as `null` deletes the preference and goes back to the default value.
- `local.*` keys belong to the machine and are not accepted.
- Keys in use: `grid.copyFormat`, `query.maxRows`, `duckdb.extensionRepository`.
- `duckdb.extensionRepository` must be an `http(s)://` address or a folder
  with its full path (or empty); anything else is refused with
  `BadRequest` ([Extension repository](results-store.md#extension-repository)).

## Logs ([`troubleshooting.md`](troubleshooting.md))

| Command | args | Returns |
|---|---|---|
| `logs_list` | — | `[{ name, size, modified, current }]`, the file written last first |
| `logs_page` | `{ file, before? }` | `{ entries, start, end, size, reset }`: the page that ends at `before` (the file's tail when absent) |
| `logs_since` | `{ file, after }` | the same, with what was appended after `after` (follow mode) |
| `logs_export` | `{ file?, path }` | `void`: copies the whole `file`, or zips every log file when `file` is absent, to `path` (from the save dialog) |
| `logs_open_folder` | — | `void` |

- `file` is a name, never a path: only regular files directly inside the logs
  folder are read (`..`, separators and links are refused).
- An entry is `{ offset, ts, level, target, source, message, raw }`: `level`
  `error`, `warn`, `info`, `debug` or `trace`, `source` `app`, `ui` or
  `driver:<package>`, `raw` every line of the entry as in the file. A line
  with no timestamp belongs to the entry above it; at the top of a page it
  comes as an entry with `level: null`, which the interface joins to the
  entry before it.
- A page reads about 256 KiB backwards (`logs_page`) or 1 MiB forwards
  (`logs_since`), always on whole lines. `reset: true` means the file is
  shorter than the offset asked for: read the tail again.

## Downloadable drivers

See [`on-demand-drivers.md`](on-demand-drivers.md).

| Command | args | Returns |
|---|---|---|
| `drivers_packages` | — | `{ on_demand, packages: [{ package, label, version, drivers, size, installed, available, previous, status: { kind, … }, min_app_needed }] }` |
| `drivers_install` | `{ package }` | `void` (progress arrives through `component-download`) |
| `drivers_remove` | `{ package }` | `void` |
| `drivers_check_updates` | — | `void` (looks up the index right away; new versions of installed drivers are downloaded in the background and announced through `drivers-changed`) |
| `drivers_rollback` | `{ package }` | `void` (discards the version in use and new connections use the previous one) |

- `on_demand` is `false` in builds that bundle all the drivers (development).
  In that case the list comes back empty.
- `installed` is the bytes on disk, or `null` if it hasn't been downloaded yet.

## Cloud sync

How it works: `docs/sync.md`. The providers are
`google_drive | onedrive | folder`.

| Command | args | Returns |
|---|---|---|
| `sync_status` | — | `{ config, providers, status, dirty, last_sync_at }` |
| `sync_connect` | `{ provider, folder }` | `{ account, remote: { updated_at, device, app_version } \| null }` |
| `sync_cancel_connect` | — | `void` |
| `sync_setup` | `{ passphrase, mode: "upload" \| "restore" }` | `SyncAction` |
| `sync_now` | — | `SyncAction` |
| `sync_upload_now` | — | `SyncAction` |
| `sync_restore_now` | — | `SyncAction` |
| `sync_set_auto` | `{ auto }` | `void` |
| `sync_set_passphrase` | `{ passphrase }` | `void` |
| `sync_change_passphrase` | `{ current, new }` | `SyncAction` |
| `sync_disconnect` | `{ delete_remote }` | `void` |
| `sync_local_backups` | — | `[{ path, updated_at, device, size }]` |
| `sync_restore_local` | `{ path }` | `void` |

What each one does:

- `sync_connect`: signs in in the browser (OAuth) or validates the folder, and
  looks for an existing backup. It doesn't sync anything yet.
- `sync_setup`: does the first upload or restore and then stores the
  passphrase in the keychain.
- `sync_now`: automatic sync (uploads, restores or resolves a conflict).
- `sync_upload_now`: replaces the backup with what is on this machine.
- `sync_restore_now`: replaces what is on this machine with the backup.
- `sync_set_passphrase`: stores on this machine the passphrase changed on
  another one. It first verifies it against the backup.
- `sync_change_passphrase`: reencrypts the backup with a new salt.
- `sync_disconnect`: forgets the account and the passphrase on this machine
  and, if requested, deletes the backup.
- `sync_local_backups`: lists the copies saved before each restore.

`SyncAction` is one of these:

- `{ action: "up_to_date" }`
- `{ action: "uploaded", previous_kept }`
- `{ action: "downloaded", local_backup, device }`

Errors: `wrong_passphrase` (the passphrase doesn't open the backup), `sync_auth`
(the account has to be connected again) and `sync` (provider or folder failure).

Events:

- `sync-status`, with `{ running, last_error, last_error_kind, last_action, last_run_at }`.
- `sync-applied`, when a restore replaced the local state: the UI reloads
  connections, queries and preferences.

## Code quality ([`code-quality.md`](code-quality.md))

| Command | args | Returns |
|---|---|---|
| `lint_script` | `{ connection_id, sql, skip_syntax? }` | `LintFinding[]` |
| `lint_rules` | — | `Rule[]` |
| `check_syntax` | `{ connection_id, database?, sql }` | `SyntaxCheck` |

- `LintFinding`: `{ rule, severity, start, end, line, params }`. `start` and
  `end` are JS string indexes (UTF-16), `line` is the line of `start` (from 1)
  and `params` carries the values the message shows.
- `severity` is `error`, `warning` or `info`.
- `Rule`: `{ id, severity, groups }`. `groups` are the engine groups it applies
  to (`sql`, `tsql`, `postgres`, `mysql`, `oracle`, `influxql`, `cql`,
  `mongodb`, `couchdb`, `search`, `redis`, `etcd`, `cypher`, `dax`, `qdrant`,
  `chroma`, `milvus`, `pinecone`, `weaviate`, `ahnlich`, `lancedb`,
  `helixdb`).
- `lint_script` is text analysis only: it doesn't query the database. Each
  rule's texts are in the interface. On engines with a parser grammar, the
  `syntax` rule also reads each statement it can be sure of;
  `skip_syntax: true` (the rule is off in Settings) skips that parse.
- `check_syntax` ("Verificar sintaxis") asks the server to parse `sql`
  without running any of it. `SyntaxCheck`: `{ supported, findings, checked,
  skipped }`, with findings of rule `syntax-server`.
  - `checked`: `{ start, end, line }[]`, the statements the server really
    parsed, at UTF-16 offsets of `sql`. The others weren't sent (DDL where
    parsing could run it, a parse-mode switch, a block). An older driver
    host or Bastion answers it empty: unknown, none reads as verified.
  - `skipped`: `{ start, end, line, reason }[]`, the statements the check
    left out on purpose, with why (`reason`: a backend message, in
    Spanish): a SQL Server batch that could switch `PARSEONLY` off, the
    statements left when the drivers' 30 s budget runs out.
  - It runs on a dedicated read-only session, dropped after the check. The
    drivers send statements for 30 s at most; a server that doesn't answer
    within 60 s fails the check.
  - A text with more than 1000 statements is refused.
  - `supported: false` when the engine, or an older driver host or Bastion,
    has no server check.

## Document the database ([`database-docs.md`](database-docs.md))

| Command | args | Returns |
|---|---|---|
| `dbdocs_outline` | `{ connection_id, database }` | `{ schemas, kinds, foreign_keys, dependencies }` |
| `dbdocs_generate` | `{ connection_id, database, run_id, path, options }` | `{ path, tables, objects, bytes, notes }` |
| `dbdocs_open` | `{ path, reveal }` | `void` |

- `dbdocs_outline`: what the dialog offers. `kinds` is the number of objects
  per type.
- `options`: `{ format: "html" | "markdown", schemas, tables, views, routines,
  triggers, others, source, indexes, foreign_keys, dependencies, diagram,
  labels }`. `labels` are the document's texts in the interface language;
  without them, Spanish.
- `dbdocs_generate` runs in a read-only session. It adds the format's extension
  if the name doesn't have it.
- `dbdocs_open` opens the file (or shows it in its folder with
  `reveal: true`) and only accepts files written by this run of DBine.

Event: `dbdocs-progress`, with `{ run_id, done, total, phase }` (`phase` is
`objects`, `schema`, `columns`, `source` or `writing`).
Cancel: `cancel_query` with `session_id: "docs:<run_id>"`.

## Query builder ([`query-builder.md`](query-builder.md))

| Command | args | Returns |
|---|---|---|
| `build_query` | `{ connection_id, spec, session_id? }` | `{ sql, warnings, features }` |
| `preview_built_query` | `{ connection_id, spec, session_id }` | `{ sql, columns, rows, truncated, elapsed_ms }` |

- `spec`: `{ database, tables, joins, columns, distinct, limit }`.
- `features` is what the engine offers (joins, `GROUP BY`, `HAVING`,
  aggregates, `DISTINCT`, `ORDER BY`, limit, `OR` groups, operators); the
  interface hides the rest. `warnings` are notices about what the engine
  doesn't do.
- `preview_built_query` brings up to 100 rows in a read-only session.
  Cancel: `cancel_query` with `session_id: "qb-preview:<session_id>"`.

## Data subset ([`data-subset.md`](data-subset.md))

| Command | args | Returns |
|---|---|---|
| `subset_plan` | `SubsetArgs` | `SubsetPlan` |
| `subset_run` | `SubsetArgs` + `{ masks, confirm, seed? }` | `SubsetReport` |

- `SubsetArgs`: `{ run_id, connection_id, database, table, filter, children,
  target_connection_id, target_database }`. `filter` is `{ expression,
  columns, limit }`, with `limit` `{ kind: "all" }`, `{ kind: "rows", count }` or
  `{ kind: "percent", percent }`. `children` is `{ depth, max_rows }` or
  `null`.
- `masks`: per table (`{ schema, name, columns }`), one rule per column:
  `keep`, `fake` (with `kind`), `shift_date` (`days`), `noise` (`percent`),
  `fixed` (`value`), `null` or `hash`.
- `subset_plan` only reads (source and target). It returns the tables in write
  order, the total rows, the cut cycles, the notes and `confirm_label` (the
  text to type if the target is a production one).
- `subset_run` rejects a read-only target and, if it is a production one, a
  `confirm` different from `confirm_label`. Without `seed`, it uses a random
  one per run.
- `SubsetReport`: `{ tables, notes, elapsed_ms, cancelled }`. Each table
  carries `status`: `done`, `error`, `cancelled` or `skipped`.

Event: `subset-progress`, with `{ runId, phase, table, rows, total }`
(`phase`: `read`, `collect`, `create`, `insert`, `cycles`, `constraints`,
`done`). Cancel: `cancel_query` with `session_id: "subset:<run_id>:src"` and
`"subset:<run_id>:tgt"`.

## Optimize query ([`query-optimizer.md`](query-optimizer.md))

| Command | args | Returns |
|---|---|---|
| `optimizer_analyze` | `{ connection_id, database, sql, run_id }` | `Analysis` |
| `optimizer_ai` | `{ connection_id, database, sql, run_id, provider, model?, plans }` | `{ candidates, none, sent }` |
| `optimizer_compare` | `{ connection_id, database, run_id, versions, runs?, max_rows? }` | `Measure[]` |
| `optimizer_cancel` | `{ run_id }` | `void` |

- `Analysis`: `{ language, dialect, engine, writes, supports_explain,
  candidates, notes, hints, warnings, plans, cost, skipped }`.
- `Candidate`: `{ id, source, rule, params, title, explanation, sql, verify }`
  with `source` `rule`, `ai` or `user`.
- `versions` of `optimizer_compare`: `[{ id, sql }]`, the original first.
  `runs` goes from 1 to 20 (3 by default) and `max_rows` is 100000 by default.
- `Measure`: `{ id, executed, error, runs_ms, min_ms, avg_ms, rows, truncated,
  checksum, equivalent, cost, plans, plan_error }`. `equivalent` is `null`
  when it couldn't be verified.
- A query that writes data is not run: only its estimated plan is measured.
- `optimizer_ai` sends the query, the tables' structure and a summary of the
  plan; never rows.

Event: `optimizer-progress`, with `{ run_id, measure }`, one per version.
Cancel: `optimizer_cancel`, or `cancel_query` with
`session_id: "optimize:<run_id>"`.

## Mail for scheduled tasks ([`scheduled-tasks.md`](scheduled-tasks.md#settings--mail))

| Command | args | Returns |
|---|---|---|
| `mail_settings_get` | — | `{ settings, password_saved }` |
| `mail_settings_save` | `{ settings, password? }` | `{ settings, password_saved }` |
| `mail_test` | `{ settings, password?, to }` | `string` |

- `settings`: `{ host, port, security, user, from_address, from_name }` with
  `security` `starttls`, `tls` or `none`. `settings` is `null` if there is no
  saved server yet.
- The password goes to the keychain. If `password` comes empty, the saved one
  is kept; without `user`, it is deleted.
- `mail_test` uses the form as is, saved or not, and returns the send summary.

## Search the database ([`search.md`](search.md))

| Command | args | Returns |
|---|---|---|
| `search_database` | `{ connection_id, database, search_id, query, names?, code? }` | `{ hits, scanned, unreadable, truncated, cancelled, from_catalog }` |

- `query`: `{ text, case_sensitive, whole_word, kinds, max_hits }`. Without
  `kinds`, it searches all types that have code; with `"column"`, in column
  names. Without `max_hits`, it stops at 2000.
- A hit is `{ kind, schema, name, parent, line, text }`. `line` 0 is a match in
  the name; for a column, `parent` is the table and `text` its type.

Event: `code-search-progress`, with `{ search_id, done, total, hits }` (the new
hits). Cancel: `cancel_query` with `session_id: "search:<search_id>"`.

### Find a value in the data

| Command | args | Returns |
|---|---|---|
| `search_values` | `{ connection_id, database, search_id, value, mode?, case_sensitive?, schemas?, table_filter?, kinds?, max_per_table?, table_time_limit_s?, key_pattern? }` | `{ hits, tables, searched, skipped, capped, truncated, cancelled }` |

- `mode`: `exact`, `contains` (the default) or `starts_with`. Case-insensitive
  unless `case_sensitive`.
- `schemas`: the schemas to search, exactly; empty, every one.
  `table_filter`: text the table's name contains, ignoring case.
- `kinds`: the column kinds to search, of `text`, `number`, `date`, `uuid`
  and `json`; empty, all five. Numbers are searched only when the value is a
  number, dates only when it is a date or date-time, UUIDs when it is one or
  part of one. Binary columns never are.
- `max_per_table`: hits per table, 100 by default, 1 to 1000.
  `table_time_limit_s`: 30 by default, 1 to 600; a table that takes longer is
  interrupted and listed in `skipped`.
- `key_pattern`: on engines with key search, the keys to look at.
- A hit is `{ table, column, kind, value, whole, key }`: `value` is cut to 200
  characters around the match unless `whole`; `key` is the row's primary key
  as `[{ column, value }]`.
- `skipped`: `[{ table, reason, message }]`, `reason` `time` or `error` (a
  table the engine can't search is one too, with the engine's reason).
  `capped`: the tables that reached `max_per_table`; on engines with key
  search, the key pattern when the search stopped before reading every key.
  `truncated`: the search stopped at 10,000 hits.

Event: `value-search-progress`, with `{ search_id, done, total, hits, skipped,
capped }` after each table (the new hits). Cancel: `cancel_query` with
`session_id: "search:<search_id>"`, which reaches the search also while it
connects and after it replaces its session.

## Find in files ([`find-in-files.md`](find-in-files.md))

| Command | args | Returns |
|---|---|---|
| `find_in_files` | `{ text, regex?, case_sensitive?, whole_word? }` | `{ groups, hits, truncated, timed_out }` |
| `find_in_files_cancel` | none | `null` |

- A group is its source plus `hits`: `{ source: "project", project_id, path }`,
  `{ source: "library", script_id, name, folder }` or `{ source: "query",
  query_id, connection_id, database, name }`; projects first, then the
  Library, then the saved queries.
- A hit is `{ line, column, length, preview, preview_at }`: `line` and
  `column` 1-based, `column`, `length` and `preview_at` (the match's place in
  `preview`) in UTF-16 units, as the editor counts them.
- It stops at 5,000 hits or after 20 seconds (`truncated`; `timed_out` for
  the time), with the hits found so far. An invalid regular expression is a
  `bad_request` error.
- A project's files are the ones `git ls-files --cached --others
  --exclude-standard` lists; outside a repository, a walk of the folder
  without `node_modules`, `target`, `dist`, `build` and the like.
- One search per window: a new one, or `find_in_files_cancel`, stops the
  running one, which then fails with `cancelled`.

## Copy connection string ([`connection-strings.md`](connection-strings.md))

| Command | args | Returns |
|---|---|---|
| `connection_string_info` | `{ connection_id, database }` | `{ formats, database, notes, has_secrets, blocked }` |
| `connection_string_build` | `{ connection_id, database, format, include_secrets, reveal, password? }` | `{ text, notes, secret }` |

- `formats`: `{ id, label }`, the engine's formats (`uri`, `libpq`, `adonet`,
  `jdbc`, `sqlalchemy`, `odbc`, `node`, `go`, `oracledb`, `easyconnect`,
  `azure`, `path`). An empty `label` is named by the UI.
- `notes`: `{ code, args }`, translated by the UI (`connString:note.<code>`).
- `blocked`: `vault_db` or `iam` when secrets can't be included, else `null`.
- Without `include_secrets` the text has placeholders; with it and without
  `reveal`, the mask. With both, the secrets are resolved as a connect does
  (it can fail with `password_required`, `secret_source_approval` or
  `secret_source_unlock`, which the UI answers and retries); `password` is a
  password typed for this string only. `secret` says whether one is in
  `text`.
- Not exposed to MCP, the assistant or the phone.

## Health check ([`health-check.md`](health-check.md))

| Command | args | Returns |
|---|---|---|
| `database_health` | `{ connection_id, database, run_id }` | `{ checks, checked_at, skipped }` |

- A check is `{ id, category, title, severity, detail, objects, fix }`, with
  `severity` `ok`, `info`, `warning` or `critical`. They come ordered from most
  to least severe.
- `fix` is a script that the interface opens in a query; it is never run by
  itself.
- Cancel: `cancel_query` with `session_id: "health:<run_id>"`.

## Test data ([`test-data.md`](test-data.md))

| Command | args | Returns |
|---|---|---|
| `datagen_preview` | `DataGenArgs` | `{ table_columns, generators, columns, rows }` |
| `datagen_run` | `DataGenArgs` | `{ rows, elapsed_ms }` |

- `DataGenArgs`: `{ connection_id, database, table, columns, rows, seed?,
  gen_id, batch }`. Each element of `columns` is `{ name, generator, params,
  null_percent }`; columns that aren't named go as `auto`.
- `datagen_preview` returns up to 20 sample rows. `datagen_run` accepts from 1
  to 10,000,000 rows, inserts `batch` at a time (1 to 5000) and rejects
  read-only connections.

Event: `datagen-progress`, with `{ id, rows, total }`. Cancel:
`cancel_query` with `session_id: "datagen:<gen_id>"`.

## Database properties ([`database-properties.md`](database-properties.md))

| Command | args | Returns |
|---|---|---|
| `database_properties` | `{ connection_id, database }` | `DatabaseProperties` |
| `alter_database_script` | `{ connection_id, database, changes }` | `string` |
| `alter_database` | `{ connection_id, database, changes }` | `void` |

- `DatabaseProperties`: `{ fields, values, info, choices, warnings }`.
- `changes` is field → new value, only what changed. With no changes,
  `alter_database` does nothing. `alter_database_script` returns the script
  that is shown before applying.

## Notebooks ([`notebooks.md`](notebooks.md))

| Command | args | Returns |
|---|---|---|
| `notebook_parse` | `{ text }` | `Notebook` |
| `notebook_serialize` | `{ notebook, rows_per_cell?, bytes_per_cell? }` | the `.ipynb` text |
| `notebook_read` | `{ path }` | `{ notebook, text_hash }` |
| `notebook_write` | `{ path, notebook, rows_per_cell?, bytes_per_cell? }` | `()` |
| `notebook_export` | `{ notebook, format, rows_per_cell?, bytes_per_cell? }` (`html` or `markdown`) | the exported text |
| `notebook_open_link` | `{ url }` | `()` |

- `Notebook`: `{ target, save_results, save_results_set, cells, origin,
  extra_metadata, warnings }`. `save_results_set` (read only, never written
  to the file) says whether the file stated `save_results`; a foreign
  notebook doesn't, and in a git project the UI then saves it without
  results. A cell is `{ id, kind, source, language, target, keep_result,
  chart, execution_count, result, raw }`, with `kind` `markdown`, `sql` or
  `foreign` (a cell in another language, kept unchanged). Targets are names:
  `{ connection, database, environment }`.
- Previews are capped **per cell** when serializing and exporting: rows
  from 1 to 1000 (default 100), shared by the cell's statements in order, and
  bytes from 64 KiB to 8 MiB (default 1,000,000) for all of the cell's
  outputs, messages, error and chart points included (an error keeps at
  least its first 2,000 characters; a cut sets `result.truncated`).
  `save_results: false` or a cell's `keep_result: false` keep only the
  summary.
- Credentials never go in or out: credential-like keys in the metadata, a
  target's `connection` that looks like a connection string or URL, and the
  connection strings of `%%sql` cells are dropped on read, with a message in
  `warnings`.
- `notebook_read` and `notebook_write` only accept absolute paths to
  `.ipynb` files; `notebook_read` refuses files over 64 MB. Notebooks inside projects use the projects' file commands
  with the text from `notebook_serialize`.
- `notebook_open_link` opens only `http`, `https` and `mailto` addresses.
- Opening a `.ipynb` from the system (`open_file`, `open_files_take`) returns
  `{ kind: "notebook", path }` and creates no connection.

## Function completion ([`query-editor.md`](query-editor.md#function-completion))

| Command | args | Returns |
|---|---|---|
| `function_catalog` | `{ connection_id, database? }` | `FunctionInfo[]` |
| `local_function_catalog` | none | `FunctionInfo[]` |
| `routine_parameters` | `{ connection_id, database?, routine: ObjectRef }` | `RoutineSignature[]` |

- `FunctionInfo`: `{ name, kind, args, returns, description, schema, language }`.
  `kind` is `Scalar`, `Aggregate`, `Window`, `Table`, `Operator`, `Command`
  or `Procedure`. A procedure travels as `kind: "command"` with
  `procedure: true` (in the plugin protocol, through Bastion and to the web
  side): an app older than `Procedure` reads that kind and its SQL editors
  never offer a command, where an unknown kind would fail to decode and drop
  the channel. `api/functionInfo.ts` turns it back into `procedure`. A kind
  from a newer driver reads as `Unknown` and is never offered.
  `language` is empty for the editor's own language; the SQL lines of the
  Elasticsearch, OpenSearch, Open Distro and Solr consoles carry `sql`.
- `function_catalog` returns the connection's functions for that database (an
  absent or empty `database` is the connection's default). An engine without a
  catalog returns an empty list, not an error. The list is kept per connection
  and database until the connection disconnects, reconnects, is edited or is
  deleted. The read runs on the database's metadata session with a 30 s limit;
  one that runs out of time leaves an empty list until the connection
  reconnects.
- `local_function_catalog` returns DuckDB's functions for the notebooks'
  DataFrame SQL cells. It never downloads DuckDB: the list is empty until
  DuckDB is on the computer, and is read once per app run after that.
- `routine_parameters` returns the parameters of a user's function or
  procedure, one `RoutineSignature` per overload:
  `{ params: [{ name, data_type, mode, has_default }], returns }`, where
  `mode` is `in`, `out`, `in_out` or `variadic` and `returns` is empty for a
  procedure. `routine` names it as its `function_catalog` entry does: `schema`
  is the entry's `schema` (`null` when empty), `name` its `name`, and `kind`
  is `procedure` for a `Procedure` entry, `function` otherwise. The read runs
  on the database's metadata session with a 10 s limit, and nothing is kept
  app-side (the editor keeps each routine's answer). An engine without
  routine parameters, or a driver host older than the call, answers `[]`; an
  unknown routine answers `[]` too.

## Data compare of two queries ([`data-compare.md`](data-compare.md))

| Command | args | Returns |
|---|---|---|
| `data_compare_query` | `{ left, right, columns, options?, run?, equal? }` | `{ …DataCompareResult, right_columns, right_types }` |
| `data_compare_query_columns` | `{ side, run? }` | `{ columns, sample }` |

- `left`, `right` and `side` are `{ connection_id, database?, query }`: the
  connection, its database (empty: the connection's default) and a query in
  that engine's language. `connection_id` and `query` can't be empty.
- `columns` is `[{ left, right, key? }]`: each compared column's name in the
  left result and in the right one; those with `key: true` pair the rows, and
  at least one is needed.
- `options` is `{ absolute?, relative?, null_as_blank?, ignore_case?, trim? }`,
  all optional: `absolute` is the largest difference between two numbers that
  still counts as equal, and `relative` the same as a fraction of the larger
  one (`0.001` is 0.1 %); `null_as_blank` makes NULL equal a blank value
  (0, an empty text or false); `ignore_case` and `trim` apply to text, keys
  included. The key never takes a tolerance.
- `equal: true` also lists the equal rows (`equal`, the first `equal_limit`
  in key order, and `listed.equal`), as in a table compare
  ([`data-compare.md`](data-compare.md#the-equal-rows)); they page with
  `data_compare_rows` as `kind: "equal"`.
- `data_compare_query` reads both results whole, each on a read-only session
  of its own (`dcmp:<run>:left` and `dcmp:<run>:right`), and returns the
  table compare's result (`id`, `key`, `columns`, `types`, `counts`, the
  sample rows, `duplicate_keys`, `diff_truncated`, `diff_limit`, `listed`…)
  plus `right_columns` and `right_types`, the right side's names and types of
  the compared columns (`columns` and `types` are the left's). The `id` works
  with `data_compare_rows`, `data_compare_export`, `data_compare_explain` and
  `data_compare_ai_filter` as a table compare's does; `data_compare_script`
  refuses it (a query isn't a table, so there is no script). It fails, with
  the reason, instead of comparing a result partially: one the engine cut, a
  query with more than one result set or none with columns, a paired column
  missing, or a repeated column name.
- `data_compare_query_columns` runs the query until its first row, on a
  read-only session of its own, and returns `columns` (`[{ name, type_name }]`
  of the first result that has columns) and `sample`, that result's first row
  when it has one. It is what the key suggestion looks at.
- **Event:** `data-compare-progress` `{ run, side, rows, phase, differences }`
  while `data_compare_query` runs, as for tables.
- **Cancel:** `data_compare_cancel { run }` stops both reads and the work on
  disk of `data_compare_query`, and the read of `data_compare_query_columns`.
  `run` is the UI's id (empty: the command makes one).

## Command line (`dbine`) ([`cli.md`](cli.md))

Settings › General's row for the `dbine` command in the terminal (macOS: a
link at `/usr/local/bin/dbine`).

| Command | args | Returns |
|---|---|---|
| `cli_command_status` | — | `{ supported, link, app, state, blocked }` |
| `cli_command_install` | — | the same, after creating or updating the link |
| `cli_command_uninstall` | — | the same, after removing the link |

- `supported`: only on macOS; elsewhere the installer puts the command on the
  path, and `install`/`uninstall` answer `bad_request`.
- `state`: `missing`, `current` (a link to this copy), `other_copy` (a link
  to another DBine app) or `foreign` (anything else, never replaced).
- `blocked`: why this copy can't be linked (a disk image, a temporary copy, a
  development build), or `null`.
- When `/usr/local/bin` isn't writable, macOS asks for an administrator;
  closing that prompt answers `cancelled`.

## Vector search ([`vectors.md`](vectors.md#vector-search))

| Command | args | Returns |
|---|---|---|
| `vector_search_query` | `{ connectionId, object: ObjectRef, request: VectorSearch }` | `VectorSearchScript` |
| `vector_map` | `{ connectionId, database, object: ObjectRef, column, sample, request: MapRequest, labelColumn?, colorColumn?, mapId }` | `VectorMap` |
| `ai_embed` | `{ provider, model, text, dims? }` | `number[]` |
| `ai_embed_models` | `{ provider }` | `[{ id, detail }]` |

These four take camelCase fields (`connectionId`, `labelColumn`), unlike most of the file; the fields inside `request` and `object` keep their snake_case names.

- `vector_search_query` asks the connection's driver (`Driver::vector_search`) for the native query of a search and runs nothing. The UI then runs the script like any other read, so the connection's read-only mode and approvals apply. `VectorSearch` is `{ column, query, k, metric?, threshold?, filters?, keywords?, fusion?, alpha?, column_type?, index?, columns?, column_types?, keywords_column?, server_version? }`, with `query` one of `{ kind: "dense", values }`, `{ kind: "sparse", indices, values, dims? }` or `{ kind: "text", text }`, and `fusion` `"rrf"` or `"weighted"`. The answer is `{ text, score_column, higher_is_closer }`: the query in the engine's language, the result column that holds each row's score or distance, and whether a higher score is closer. A request the engine's spec doesn't offer (a metric, threshold, filters, keywords, sparse or text query it lacks, a `k` over its limit) returns `bad_request` with the reason; an invalid vector or weight returns `sql`. What each engine offers is in [engine-support.md](engine-support.md#vector-search).
- `vector_map` reads the first `sample` rows of the table (clamped to 3 to 5,000) with `browse_query`, on a read-only session of its own, and projects and clusters their vectors in the `dbine-vecmap` crate. `request` is `{ projection: "pca" | "tsne" | "umap", dims: 2 | 3, clustering?: { method: "k_means", k } | { method: "dbscan", eps, min_points }, neighbors?, normalize? }` (`normalize` defaults to true: cosine distances). `labelColumn` names each point (absent: the first column that isn't a vector) and `colorColumn` carries the values the points are coloured by. The answer is `{ points: [x, y, z][], clusters?, neighbors, labels, colors, read, skipped }`: each point's coordinates scaled to -1 to 1 (`z` is 0 in 2D), its cluster (`-1` is DBSCAN noise; absent without clustering), its nearest points in the sample (indexes into `points`, closest first), its label and colour value, how many rows were read and how many were left out (NULL vectors and vectors of other dimensions). Every number is about that sample, not the table. A table that returns no rows, or lacks `column`, returns `bad_request`.
- **Cancel (`vector_map`):** `cancel_query` with `session_id` `vmap:<mapId>` stops the read and the projection (`cancelled`). The session is removed when the command ends.
- `ai_embed` turns `text` into a vector with an embeddings model of a provider set up for the assistant: `provider` is `embedded`, `ollama`, `lm_studio`, `openai`, `azure_openai`, `gemini`, `xai` or `openai_compatible`; `anthropic`, `claude_code` and `codex` can't embed and return `bad_request`. A built-in model (`nomic-embed-text-v1.5`, `bge-m3`) must be downloaded first (`ai_download_model`, event `ai-download`). When `dims` (the column's dimensions) is given, the answer's length is checked against it: a longer answer is asked again once for `dims` (the `dimensions` parameter), and a mismatch returns `bad_request`; a vector is never cut. The built-in models give their own length only. A provider that fails returns `connect`. It has no event and no cancel; each request to the provider times out after 60 s.
- `ai_embed_models` lists the provider's embedding models, `id` being what goes in `ai_embed`'s `model`: the built-in catalog with `detail` saying whether each is downloaded, and, for Ollama, LM Studio and the API-key providers, the models whose name looks like an embedding model (an API-key provider that isn't configured returns `bad_request`). Any other model can be typed by hand.

## Configuration compare ([`config-compare.md`](config-compare.md))

| Command | args | Returns |
|---|---|---|
| `server_settings` | `{ connection_id, database }` | `ServerSettings` |
| `settings_script` | `{ connection_id, changes: SettingsChanges }` | `{ statements, warnings }` |

- `server_settings` reads the connection's configuration (`Session::server_settings`) on a session of `database` (`""`: the connection's own; the database's settings and extensions come only when one is given). `ServerSettings` is `{ version, edition?, settings, extensions, notes }`; each setting `{ scope: "server" | "database", category?, name, value?, hash?, unit?, kind?, default?, source?, description?, restart?, pending_restart, read_only, host_specific }`, each extension `{ scope, name, version?, kind, status? }`. A secret has no `value`, only `hash` (SHA-256, hex). An engine without it returns `unsupported`.
- `settings_script` asks the target connection's driver (`Driver::settings_script`) for the statements that apply `changes` (`{ database?, settings: [{ scope, name, value?, unit?, restart? }], extensions: [{ scope, name, kind, version?, action: "install" | "update" | "remove" }] }`; `value` absent: back to the default). It runs nothing: the UI opens the statements in a query tab.
- Snapshots are kept with `sealed_get` / `sealed_set` in the slot `config_snapshots` (a JSON array of `{ id, name, taken_at, connection, driver, database, settings }`).
