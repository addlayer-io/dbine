# Configuration compare

Compares the configuration of two servers, or of a server and a saved
snapshot: every setting the engine reports, the extensions, plugins and
modules installed with their versions, and the engine's version and edition.
Something that works in one environment and not in another often comes from
a setting that drifted; this shows it, and writes the engine's own script
that makes one side like the other. It complements
[schema compare](schema-compare.md) and [data compare](data-compare.md).

Which engines read their configuration and which write the script, with
what each one reads, is in
[`engine-support.md`](engine-support.md#configuration-compare).

## How to use it

- Right-click a connection › **Compare configuration…**, or a database ›
  **Compare configuration…** (to include that database's own settings and
  extensions), or the command palette. The tab opens with that connection
  on the left.
- Each side is a **Connection** (and, on engines with databases, a
  **Database**) or a **Snapshot**. **Compare** reads both sides. The
  database is optional: without one, only the server's settings are read.
- At the top: both versions and editions (marked when they differ) and, per
  side, what couldn't be read and why (a view the user can't see, a managed
  service that hides its configuration).
- The results call each side by its name: the connection (and database) or
  the snapshot. Long names end in an ellipsis; hovering shows them whole.
- **Parameters** tab: one row per setting, with each side's value, the
  engine's default, where each value comes from (configuration file,
  `ALTER SYSTEM`, command line, default…) and marks for:
  - a change needs a **restart**;
  - it was changed and is **waiting for a restart**;
  - it **can't be changed** (compiled in, reported only);
  - it's a **secret** (see below);
  - it's **this host's own** (paths, ports, addresses, server ids, and what
    the client connection set rather than the server).
  Clicking a row shows the engine's description of the setting.
- **Extensions and plugins** tab: each one with its version on each side.
- Filters: the counts of **Different**, **Only in** each side and
  **Identical** (each one turns its rows on and off; **Identical** starts
  off), a search by name or category (on both tabs), the scope (server,
  database or both) and **Show host-specific ones** (off by default: they
  differ on every server by nature).
- Picking a connection picks its default database; clearing the database
  compares only the server's settings.
- **⇄** swaps the sides.

## How values compare

Values are compared on their meaning, not their text:

- A number with the engine's unit is compared in bytes or milliseconds:
  `4096` `kB` equals `4MB`, `16384` × `8kB` equals `128` `MB`. A negative
  number is a sentinel (`-1`: off, unlimited) and is never scaled.
- Booleans: `on`, `true`, `yes`, `1`, `enabled` are the same; so are their
  opposites.
- Enumerations ignore case; lists (`shared_preload_libraries`,
  `search_path`) ignore the blanks around commas but keep the order.
- Any other text is compared exactly.

A number shows the engine's own value and unit, and the size when it isn't
obvious: `16384 8kB (128 MB)`.

## Secrets

A setting whose value can hold a password, a key or a connection string
(`primary_conninfo`, `masterauth`, `requirepass`, archive commands…) never
leaves the driver in the clear: the driver replaces its value with its
SHA-256 hash. Two servers still compare as equal or different, but the value
is never shown, exported, stored in a snapshot or written into a script
(the script leaves it out and says so: it has to be set by hand).

## Making one side like the other

Mark the different settings and extensions to change (the different ones
that can change are marked when the comparison ends; each host's own are
not), then **Generate script to match… › Make “…” match “…”**, one entry per
direction, each naming both sides. The
target must be a connection (not a snapshot) whose engine writes the script.

- The script is the engine's own commands (`ALTER SYSTEM SET`, `SET
  PERSIST`, `sp_configure` + `RECONFIGURE`, `ALTER DATABASE … SET`,
  `CONFIG SET`, `PUT _cluster/settings`…) for the target's connection and
  database, opened in a new query tab. **DBine never runs it**: it's
  reviewed and run like any other query.
- Values go in the target's unit (`4` `MB` on one side becomes `4096` on a target
  that counts `kB`); a value that doesn't convert exactly is left out. A
  setting only the target has goes back to its default. Settings that can't
  change, secrets and settings the target doesn't have are left out, listed
  with the reason. When nothing is left to write, DBine
  says why and opens no tab.
- Extensions: installed, updated to the other side's version, or removed,
  where the engine has commands for it.
- The engine's warnings come with it: which changes need a restart, which
  settings only a configuration file sets (named with the file), and that
  managed services (RDS, Cloud SQL, Azure…) change their configuration from
  their console or parameter groups.
  Engines that can write only part of it (or, like Aurora MySQL, none) give
  the rest as warnings: a script with only warnings still opens in a query
  tab, with them as comments, to be done by hand.

## Snapshots

**Save snapshot…** (the camera beside a connection side, after comparing)
keeps that side's configuration with a name, to compare a server later with
how it was, or with a server that isn't reachable now.

- Snapshots are kept **encrypted on this machine** (DBine's sealed store,
  with its key in DBine's vault), never in the clear and never in
  `localStorage`. Secrets inside them are hashes. Without a vault, nothing
  is saved and DBine says so.
- They're listed in the side's **Snapshot** picker, with a button to delete
  each one.

## Export

**Export › HTML report** writes a self-contained page with both versions,
the settings shown (the filters apply) and the extensions; **Export › CSV**
writes the settings shown. Secrets appear as `••••••`.

## For driver authors

`Session::server_settings(database)` returns a `ServerSettings` (version,
edition, settings, extensions, notes) and
`Driver::settings_script(&SettingsChanges)` the statements
(`crates/dbine-driver/src/settings.rs`). Drivers that read set
`Capabilities::server_settings`; those that write the script,
`Driver::supports_settings_script`. Every kind on the wire is a plain
string, so older apps read newer hosts. PostgreSQL's implementation
(`crates/drivers/postgres/src/settings.rs`) is the reference.
