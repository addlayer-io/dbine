# ER diagram

The ER diagram draws a database's tables as cards, with their columns, keys
and types, and its foreign keys as lines from the referencing column to the
referenced one. It opens from a database's menu in the explorer
(**Database diagram**), and saved diagrams open from **Diagrams** under the
database.

## Viewing

- **Layout:** the first time, the tables are laid out automatically: the
  referenced tables to the left of the ones that point to them, tables without
  relations in a grid below. **Rearrange** lays everything out again; cards
  can also be dragged one by one.
- **Moving around:** drag the canvas to pan; pinch or ⌘/Ctrl + wheel zooms.
  **F** fits the diagram to the view and **0** goes back to 100 %. The
  minimap, at the bottom right, shows where the view is.
- **Search:** the toolbar's search box finds tables by name; Enter goes to the
  next match.
- **Schemas:** on engines with several schemas, the schema list shows only the
  ones you pick, each with its colour.
- **Keys only:** cards show only their key columns (primary keys, foreign
  keys and the columns referenced). Tables with many columns start collapsed
  either way, with a footer that opens them.
- **The selected table:** a click selects a table and lights up its relations.
  The side panel lists its columns, keys, indexes and relations; a referenced
  table there is a link to it. A double click opens the table's data.
- **Export:** **Export** saves the diagram, as it is on the screen, as an SVG
  or PNG image.

## Saved diagrams

A database can keep any number of saved diagrams, listed under the database in
the explorer as **Diagrams**.

- **New diagram** (the node's menu) saves a diagram of the whole database at
  once, with a free name ("Diagram", "Diagram 2"…), and opens it. The
  database's own diagram (**Database diagram**) is not saved, but **Save
  diagram…** in its toolbar saves it, as it is, under a name.
- **What it keeps:** the tables it shows, where each card is, the zoom and pan,
  and a note per table. It never keeps data, and never changes not applied yet.
- **Autosave:** a saved diagram saves itself a second after each change: a card
  moved, the zoom, a note, the tables it shows. It opens where it was left.
  When the same diagram is open in another window, or changed on another
  device, the newer one wins: a tab never overwrites a version saved after
  the one it has, and reads it again instead. A diagram deleted elsewhere, or
  removed with a company's data, is never saved again: its tab says it's gone.
- **Tables:** the toolbar's **Tables** picks the tables the diagram shows, with
  a filter for long lists. **All tables** shows every table of the
  database, including the ones created later; a diagram with picked tables
  shows only those, so a new table appears only once you pick it.
- **New tables:** a table that wasn't in the diagram before (picked in
  **Tables**, or new in the database) is placed under the other cards. The
  cards that were there keep their place: nothing is laid out again until you
  press **Rearrange**. A table taken out of **Tables**, or deleted while
  editing and then discarded, comes back where it was.
- **Notes:** select a table and write its note in the side panel. A card with a
  note shows a note mark in its header, with the note as its tooltip. Notes
  aren't exported with the image.
- **Rename, duplicate, delete:** from the diagram's menu in the explorer.
  Deleting a diagram never changes the database.
- **Sync:** saved diagrams travel with the cloud backup ([sync.md](sync.md)),
  like saved queries. The ones of an opened file's connection and of DBine
  Enterprise connections stay on this computer, and a company's are deleted
  with the rest of its data when access ends. A diagram is deleted with its
  connection.

## Editing

**Edit**, in the diagram's toolbar, changes the database from the diagram.
Nothing reaches the database while you edit: the changes add up until you
review their script and run it. **Edit** shows on the engines whose table
designer can apply changes ([engine-support.md](engine-support.md#er-diagram-editing));
on a read-only connection it is disabled.

- **Tables:** a double click on a card opens it in the table designer, in a
  side panel; **Apply to diagram** puts the result back on the diagram. A
  double click on the empty canvas, or **New table**, starts a new table
  there. Only tables of the designer's kind are edited (views and other
  objects stay as they are).
- **Renames:** a table or column that already exists in the database isn't
  renamed in the diagram: as a change it would be a drop and an add, and its
  data would be lost. Use **Rename…** in the explorer, which shows what uses
  it first. A table drawn in the diagram can be renamed freely, and its
  relations follow it.
- **Relations:** where the engine has foreign keys, each column has a handle
  (●) on its right. Drag it to a column of another table, or of the same one,
  to draw a relation. Its name is proposed the way the engine names its own:
  `{table}_{columns}_fkey` on PostgreSQL, `{table}_ibfk_{n}` on MySQL and
  MariaDB, `FK_{table}_{referenced}` on SQL Server, Sybase and Oracle, and
  `fk_{table}_{referenced}` elsewhere, in the engine's case and cut to its
  longest name: 63 bytes on PostgreSQL, 30 bytes on Oracle before 12.2 and 128
  since, 64 characters on MySQL, 128 on SQL Server (never in the middle of a
  character). A longer name typed in the dialog isn't accepted. The dialog sets ON
  DELETE and ON UPDATE (or leaves them to the engine), and warns when the
  types differ or the referenced column isn't a primary or unique key. The
  same relation twice, or a column to itself, isn't drawn.
- **Deleting:** × on a card's header deletes the table (also the Delete key
  on the selected card), × on a row deletes the column, and × next to a
  relation in the side panel deletes the relation. Each one asks first and
  lists the relations that go with it: those that point to the table, or that
  start from or point to the column, also in tables the diagram doesn't show.
  A column's indexes go with it, and so do the CHECK constraints that name it
  (listed in the confirmation): the engine wouldn't drop the column while they
  use it. The table designer does the same when you remove a column, with a
  warning.
- **Changes:** new tables show as **new** and changed ones as
  **modified**. A bar under the toolbar counts the pending changes;
  **Discard** throws them away. Leaving **Edit** or closing the tab with
  changes asks first. Pending changes are never saved with the diagram.

## Snapshot

**Save as snapshot…**, in the toolbar, saves the diagram's tables as a
schema snapshot (`*.dbine-schema.json`, [schema-compare.md](schema-compare.md#snapshots)):
the tables it shows, as they'll be with the pending changes applied (tables
drawn here included, dropped ones left out), without data. Its scope is those
tables, so comparing it later against the database ignores everything else.
It works in both modes and on every engine, editable or not.

## Script and run

- **View script**, in the changes bar, asks the engine for the script of the
  pending changes, the same one the table designer and **Compare schemas**
  use. It shows in a review window with the engine's warnings (as comments at
  the top) and, when the changes drop tables or columns, the list of what goes
  with its data. Views over a changed table are dropped and made again around
  the change, as in the designer.
- **Run** asks first when the changes drop tables or columns, or when the
  script has warnings, listing them. Where the engine runs DDL inside a
  transaction (PostgreSQL, SQL Server, SQLite or DuckDB, for example), the
  script runs all or nothing: if a statement fails,
  nothing changed and the pending changes stay as they were. Elsewhere it runs
  statement by statement and stops at the first error; then the diagram is
  read again from the database, as it is now, and the review says which
  statement failed, that the ones before it ran, and lists the ones that
  didn't, to make those changes again.
- **On a production database** (a connection tagged as production, or a
  database bound to a project environment that asks before running), **Run**
  lists the script's statements and asks once before anything runs, as the
  editor does ([script-execution.md](script-execution.md)). **Don't ask
  again in this tab** stops the question for this diagram's tab, on
  its connection and database, until the tab closes. Cancelling runs nothing
  and keeps the review open.
- After a successful run, the diagram is read again from the database, the
  cards keep their places and **Edit** ends.
- **Open as query** opens the script in a new query tab instead, to run
  or change it there.
