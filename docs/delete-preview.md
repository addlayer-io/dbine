# What a delete takes with it

When rows are marked for deletion in the data grid and you click **Save**,
the dialog that shows the code to run also shows what the foreign keys that
point at those rows will do, before anything is written:

```
What the delete takes with it
CASCADE    order_items   9 rows are deleted too               View rows
  CASCADE    item_notes    6 rows are deleted too
  NO ACTION  item_locks    1 row blocks the delete
SET NULL   shipments     3 rows stay, with order_id set to NULL  View rows
NO ACTION  invoices      2 rows block the delete               View rows
✖ The delete will fail: 3 rows in other tables block it (RESTRICT / NO ACTION).
```

- **CASCADE**: the rows that reference a deleted row are deleted too. The
  tree follows them: what they take with them in turn, level by level.
- **SET NULL** / **SET DEFAULT**: the rows stay, with the key's columns set
  to NULL or to their default. The tree doesn't go below them.
- **RESTRICT** / **NO ACTION** (or no rule, the engines' default): while
  any such row exists the delete fails. The dialog says so before you try,
  with the number of rows and their tables, also when they hang below a
  cascade.

**View rows** next to a first-level table opens it filtered to the rows the
key reaches, with the grid's column filters (the same as the foreign-key
jump); the edits stay pending. It is offered when the grid can say it with
its filters: a one-column key (a list of values), or a key of several
columns for a single deleted row.

It is the same dialog as before, with the preview above the code: you
confirm with **Save** or cancel as always. Nothing else asks.

## How it is counted

- The keys are those the engine's catalog reports, the same the
  foreign-key jump and the ER diagram read (the grid already has them, so
  no second catalog read).
- Each table's rows are counted with one `SELECT COUNT(*)` on a read-only
  session of its own, through the engine's server-enforced read where it
  has one. The deleted rows are found by the same `WHERE` the `DELETE`
  uses, so the count covers exactly the rows that will go. Nothing is
  written.
- A key that leads back to a table already above it (an employee's
  manager, two tables that point at each other) is followed like any other
  and marked "(the same table again)": it ends at a level with no rows.

### Limits

Six levels of cascades, sixty tables in the tree and twenty seconds for all
the counts together. When a limit is hit the dialog says the count is
partial and why; tables left uncounted show "not counted". A count the
server refuses (a table the login can't read) shows the server's message on
that table, and the others are still counted.

A table reached along two different paths is counted once per path, so in
a schema where two cascades end at the same table, the same row can show
under both.

### What the connection says now

- **SQLite** (and libSQL) enforce foreign keys only with `PRAGMA
  foreign_keys` on. DBine turns it on for its connections; if it's off, the
  dialog says the delete takes nothing with it and nothing blocks it.
- **MySQL** and MariaDB: the same with `foreign_key_checks = 0`.

Both settings belong to a connection, and the preview reads them on its own:
it sees what a new connection gets (the server's global value on MySQL,
always on for SQLite in DBine). A `PRAGMA foreign_keys = OFF` or `SET
foreign_key_checks = 0` run in an editor tab changes only that tab's
connection, and the preview doesn't see it.

- **SQL Server**: a key disabled with `NOCHECK` does nothing and isn't shown.
- **Oracle**: a `DISABLED` constraint, the same.
- **Db2** (LUW): a `NOT ENFORCED` key, the same.
- **Spanner**: a `NOT ENFORCED` key, the same.

### Not a guarantee

`NO ACTION` is checked at the end of the statement on some engines: if the
rows that block are themselves deleted by another cascade of the same
delete, the server lets it through while the preview said it would block.
Triggers that delete or change other rows aren't followed either. The
preview shows what the declared keys do.

## Engines

Every engine whose foreign keys the server enforces. The engines with keys
that are informational only (Snowflake, BigQuery, Databricks, Redshift…)
and those without foreign keys get no preview: see
[engine-support.md](engine-support.md#delete-preview).

## The editor

A `DELETE` typed in the query editor doesn't get the preview. Its `WHERE` is
any SQL the user wrote (joins, `USING`, subqueries, functions that may
write), and turning it into a count would mean running that expression on
engines without a server-enforced read; the editor's run confirmation stays
as it is (docs/script-execution.md).
