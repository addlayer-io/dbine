# Compare schemas

Compares the structure of two databases side by side and applies the
differences in one direction or the other. It's opened from a database's menu
in the explorer: **Compare schemas…**.

## How to use it

1. **Choose the two databases.**
   - The left one is the database it was opened from; the right one, by
     default, is another database of the same connection.
   - Each side can be any connection and database, even of another engine.
   - If both sides choose a schema, those two schemas are compared with each
     other (for example `sales` against `sales_qa` in the same database).
     Tables are matched by name.
   - What belongs to the whole database and not to a schema (SQL Server's
     full-text catalogs and stoplists) is compared whichever schema you choose.
2. **Compare.** While comparing, the **Stop** button is shown, which cancels
   the comparison. On the left appear the tables, views, procedures,
   functions and triggers with their status:

   | Icon | Status |
   |---|---|
   | `≠` | different |
   | `◧` | left only |
   | `◨` | right only |
   | `=` | equal (hidden until you turn on its badge or uncheck "Differences only") |

   The badges above the list show how many there are of each. A click turns
   a status on or off, and the list shows the ones that are on; "Differences
   only" is the same as the `=` badge off. Rows you already acted on with an
   arrow stay listed.

3. **Review a table.** When you pick it, it's shown side by side: columns,
   indexes, foreign keys and primary key. What differs in each column (type,
   nulls, default value, auto-increment, comment) is highlighted. `CHECK`
   constraints go in their own section, "CHECK constraints", and the options
   of the table and its columns, in the "Table properties" row. Views and
   procedures show their code with the differing lines marked.
4. **Carry the changes with the arrows.**
   - `→` makes the right side equal to the left; `←`, the opposite. There are
     arrows per table and per column, index, foreign key or primary key.
   - If the object doesn't exist on the source side, the arrow **deletes** it
     from the other side. Each arrow's tooltip says what it's going to do.
   - **Delete** removes an object from one side without carrying it from the
     other; if it exists on both sides, it can be deleted from each one.
     Before running, "Sync" shows what depends on what's being deleted. Which
     engines and types allow it:
     [`engine-support.md`](engine-support.md#deleting-in-the-comparison).
   - Carrying a change doesn't touch the database: it only modifies that
     side's in-memory copy. The object is marked with a dot and the footer
     counts each side's unapplied changes.
   - **Undo** reverts the last step; **Discard** forgets all of a side's
     changes.
5. **Sync.**
   - Generates the script for that side's engine (`CREATE`, `ALTER`, `DROP`)
     and shows it with the warnings: data that is lost, changes that may fail
     with existing rows, things the engine doesn't allow.
   - **Open as query** puts it in an editor.
   - **Run** runs it, after confirmation, statement by statement. It stops at
     the first error and says which one it was.
   - Afterwards it re-reads that database. If something failed, what wasn't
     applied stays pending.
   - You can't sync onto a read-only connection.
   - On a production database, **Sync** lists the statements and asks once
     more before running them, like the query editor
     ([script-execution.md](script-execution.md#confirmations)). **Don't ask
     again in this tab** applies to the compare tab, on that side's
     connection and database.

Vector indexes are compared by algorithm, distance and parameters: see
[vectors.md](vectors.md#schema-compare-and-sync).

## What the script generates

The order avoids dependency errors:

1. new or changed types, domains, sequences and full-text catalogs (types
   ordered by dependency: first the ones the others use);
2. foreign keys that change or depend on columns that change;
3. tables that are dropped;
4. indexes and primary keys that change;
5. the columns;
6. the primary key and the indexes again;
7. new tables;
8. the foreign keys;
9. the dropping of types, domains, sequences and catalogs that are gone,
   after the tables that used them.

In addition:

- **Views:** those that use a table whose columns change type or are dropped
  are dropped first and re-created afterwards. PostgreSQL, for example, won't
  let you change a column used by a view. Views over tables that are dropped
  are just dropped.
- **Views and procedures:** they're replaced by dropping the previous version
  and running the other side's definition. They're only carried between
  databases of the same engine.

How each family changes a column (the per-engine detail is in
`docs/engine-support.md`):

| Family | Column change |
|---|---|
| PostgreSQL and compatibles | `ALTER COLUMN … TYPE … USING`, `SET/DROP NOT NULL`, `SET/DROP DEFAULT` |
| SQL Server, Azure SQL | `ALTER COLUMN … [NOT] NULL`. The default (a named constraint) and the indexes on the column are removed first and put back afterwards. |
| MySQL and compatibles | `MODIFY COLUMN` with the whole column |
| Oracle | `MODIFY (…)` |
| SQLite, libSQL | The table is rebuilt: new table, data copy, drop and rename. Adding columns is done in place. |

When the two sides are different engines, what is carried is converted with
the same converter as the migration (types, defaults, names), and the
conversion warnings are shown when carrying the change. What the target engine
doesn't have is dropped with a warning:

- `CHECK`, index options, full-text indexes, projections and `EXCLUDE`: they
  are dropped with a warning.
- An index's `INCLUDE` columns are kept only if the target supports them.

## Comparison

- **Matching:** tables are matched by schema and name, or by name only if two
  schemas are compared.
  - Case-insensitive by default ("Ignore case" option).
  - Columns: by name.
  - Indexes: by name and, failing that, by their columns, because generated
    names often change.
  - Foreign keys: by what they link (columns, table and referenced columns).
- **Types:** they're equal if they're written the same, regardless of case or
  whitespace, or if they mean the same: `int` = `integer` = `int4`. Between
  different engines the logical type is compared.
- **Default values:** they're compared without the wrapper each catalog adds
  (`('x')`, `'x'::text`).
- **Comments:** they count except with "Ignore comments".
- **Code:** views and procedures are compared with whitespace collapsed.
- **Indexes:** besides the columns, the `INCLUDE` (or `STORING`) columns, the
  order (`DESC`, `NULLS`), the filter, the engine's own options (fillfactor,
  compression, visibility, storage parameters…) and the type count: full-text,
  spatial and each engine's specific ones (for example `gin`, `gist`,
  `bitmap`, columnstore, `EXCLUDE`). A method DBine doesn't know is kept as
  is, not re-created as btree.
- **CHECK constraints:** they're read from the engine's catalog. In some the
  name is generated by the engine (`SYS_C…` in Oracle, `INTEG_n` in Firebird)
  and DuckDB doesn't store names.
- **Table properties:** between two databases of the same engine, the options
  of the table and its columns are compared (for example the clustering key
  in Snowflake, `SHARD KEY` in SingleStore, `ttl` in GreptimeDB or
  ClickHouse's `ASSUME`).
- **Other code objects:** besides views, procedures, functions and triggers,
  depending on the engine, sequences, synonyms, types, domains, catalogs and
  full-text stop lists (SQL Server), virtual tables (SQLite: FTS5, FTS4,
  R\*Tree) and dictionaries (ClickHouse) are compared. They're replaced with
  `DROP` and `CREATE`, and only between databases of the same engine.

What is compared in each engine and what isn't: `docs/engine-support.md`,
"Compare schemas" section.

## Snapshots, scripts folders and git

Each side of the comparison can also be something other than a live
database: pick it in the side's first selector.

- **Database:** a connection and a database, as before.
- **Snapshot:** a `*.dbine-schema.json` file. **Save snapshot…** in a side's
  `⋯` menu saves that side's schema as it was loaded (filtered by its schema,
  if one is chosen), **Save schema snapshot…** in a database's menu in the
  explorer saves a whole database, a scheduled task's **Save schema
  snapshot** step saves one on a schedule
  ([scheduled-tasks.md](scheduled-tasks.md)), and **Save as snapshot…** on an
  ER diagram saves the diagram's tables ([er-diagram.md](er-diagram.md#snapshot)).
- **Scripts folder:** a folder the script generator wrote with **One file per
  object**. DBine recognizes it by its `model.dbine-schema.json`; a folder of
  hand-written DDL is refused.
- **Git:** a snapshot, or a scripts folder's `model.dbine-schema.json`,
  committed in a project, at any commit, branch or tag (or `HEAD`). Pick the
  project and the file; the revision list shows the file's commits, and a
  branch or a tag can be typed.

### Snapshots

A snapshot holds the tables and code objects as the comparison reads them:
never data, never credentials. It's JSON with a fixed key order and sorted
lists, so saving it again from an unchanged database gives the same file and
git shows only what changed. It records the engine, the database, when it
was taken, the DBine version and its **scope**: the schemas, kinds of object
or objects it covers. What lies outside a side's scope isn't reported as
added or removed, and a sync never drops it; the report states each side's
scope. A snapshot can be up to 256 MiB, and one from a newer format version
asks you to update DBine.

An ER diagram's snapshot covers only its tables (the ones it shows, with the
changes not applied yet), so the database's other tables and its code
objects are outside its scope: compared against the live database, they're
ignored, never reported as added or removed.

### Scripts folders

In **Generate script…** (a database's menu), the destination **One file per
object (folder)** writes `<schema>/<kind>/<name>.sql` (`.cql`, `.js`…
by the engine's script language; no schema level on engines without
schemas), one file per object in the order to run them: schemas, types and
sequences, tables with their indexes, views and routines, foreign keys, then
triggers. `run-order.txt` lists them in that order, and
`model.dbine-schema.json` holds the folder's model and each file's hash. When
a file was edited by hand, or is missing, the comparison says so: an edited
script isn't what the model describes, so it isn't reflected in the
comparison. Line endings and a BOM don't count as edits. It never holds
`DROP` statements or data. The folder must be empty, or one DBine generated:
generating again rewrites its files and never touches a file DBine didn't
write. The scripts of objects no longer there are deleted only when they're
still as DBine wrote them; one edited by hand stays, and the task lists it.
A folder generated from a DBine Enterprise connection keeps that company's AI
rule, and while you're signed in to a profile that doesn't allow the AI, no AI
action reads a file or git side: **Find renames with AI**, **Review with AI**
and **Summarize with AI** are refused, and the assistant panel doesn't get a
sync script built from it.

To check a folder, DBine reads its scripts' content up to 256 MiB in all (no
single script may pass that either); a folder whose scripts add up to more
is refused. Generated scripts are DDL, so that's far above a real schema's.

### Git revisions

A revision can be a commit hash, a branch, a tag or `HEAD`. It's resolved to
its commit when the side loads, and the side, the report and a scheduled
task record the full hash. Ranges, reflog entries and revision expressions
(`~`, `^`, `:`) aren't accepted.

### Read-only sides

A snapshot, a folder or a commit is never changed: the arrows, drops and
renames only write into a live database. Two such sides give the comparison
and the report, but nothing to sync.

### Report

**Export report…** saves the comparison as a self-contained HTML page (no
external resources) or as Markdown for a pull request. It lists the added,
removed and changed objects, with each object's DDL diff, each side's origin
(with the full commit of a git side), its scope, the options and the
warnings. It reads left → right: **added** is only on the right, **removed**
only on the left, `-` lines are the left's and `+` lines the right's. It
uses the sides as they were loaded, not the changes carried with the arrows,
and holds schema only, never data.

## Modify a table

**Modify…**, in a table's menu in the explorer, opens the "New table"
designer in edit mode, with the table as it is today. You can add, change and
delete columns, indexes and foreign keys, and edit comments and options. The
table's name and schema aren't changed here: that's what **Rename…** is for.

- **Review changes…** builds a single script: the engine's `ALTER` from the
  table as it was to the edited one, with the same machinery as **Compare
  schemas**. It's shown in the SQL tab with its warnings.
- Nothing runs until **Run N statements**. If there are data-loss warnings, it
  asks for one more confirmation; on a production connection you have to type
  the table's name.
- It all runs or nothing in engines that run DDL inside a transaction.
- Views that use the table are dropped and re-created around the `ALTER`. If
  the engine rebuilds the table (SQLite, to change type or nullability), its
  triggers are re-created too.
- The designer keeps what it doesn't show: the `CHECK`s, the `INCLUDE` columns
  and index options, the order of the key's columns and other options.
- Renaming an existing column in the grid opens the **Rename** dialog in
  collect mode: it shows what depends on the column (views, routines…) and
  the rename script with the dependents rewritten. **Use in the designer**
  adds that script, which runs **first**, before the `ALTER`. Where the
  engine's `rename_spec` doesn't cover columns, the name stays fixed in the
  designer and it explains why.
- If the engine can't apply a change (a column's type in Cassandra, existing
  document fields in MongoDB), the script warns about it and nothing runs.

It's offered when the driver has a designer, `supports_schema_sync`, the
object's type is the designer's and the connection isn't read-only. The
engines that don't have it, with the reason, are in `docs/engine-support.md`
("Modify tables").

## With AI

The AI only suggests. It never runs anything and never sees data. See the
[assistant](ai-assistant.md) for the providers.

- **Probable renames.** A column or table on one side only, with its twin on
  the other side only, is probably the same thing renamed. Carried as drop and
  add, it loses the data; renamed, it keeps it. The comparison points these out
  by itself (`crates/dbine-schema/src/renames.rs`):
  - a column whose name looks like the other's (`cliente_id` and `client_id`)
    and has the same type;
  - the only unpaired column of its type on each side (`tel` and `phone`);
  - tables with nearly the same columns.

  **Find renames with AI** asks about the rest (`nombre` and `first_name`),
  sending only the names and types of what's unpaired. What comes back is
  checked against what was asked.

  Each pair shows in the table's detail, and the list marks it with `⇄`.
  **Rename on the left** and **Rename on the right** open **Rename…** on that
  side, with its impact and its script (see [rename.md](rename.md)). After the
  rename, both sides are compared again. The buttons are off on a read-only
  connection, on an engine that can't rename it, and while there are pending
  changes (comparing again would lose them).
- **Review with AI** and **Summarize with AI**, in the sync dialog, send the
  script to the assistant panel:
  - The review says what can fail or lose data. To measure it (NULLs before a
    `NOT NULL`, the longest value before narrowing a column, row counts), it
    asks for reads on that side, which you approve as with any assistant read.
  - The summary describes the changes for an approval request or a ticket.

  The assistant reads and proposes on the side whose script is open. Its code
  opens in a query on that side.

## Commands

They're in `docs/api-commands.md`, in the "Compare schemas" section:
`schema_compare_load_side`, `schema_snapshot_save` and
`schema_compare_report` for the sides, snapshots and report. The AI's
is `schema_compare_ai_renames { left, right, options, asker }` → the AI's
`RenameHint`s; the comparison's own come in `schema_compare`'s `renames`.
