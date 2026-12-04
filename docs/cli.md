# Command line (`dbine`)

DBine's own executable is also a command line: `dbine compare`, `dbine
snapshot`, `dbine export`, `dbine docs` and `dbine run` work from a terminal or
a CI job, with the connections you saved in DBine.

It is the same program as the app. Called with a command, nothing of the app
starts: no window, no Dock or taskbar icon, no updater, no MCP server and no
cloud sync. It reads the same saved connections and passwords as the app, and
writes its log to the app's `logs/app.log`.

```
dbine --help
dbine <command> --help
dbine --version
```

## Getting the command

### macOS

Settings › General › **Install the dbine command** creates
`/usr/local/bin/dbine`, a link to the DBine you are running, after asking.
When `/usr/local/bin` doesn't exist or isn't writable, macOS asks for an
administrator's password. The same row shows where the link points:

- after moving or reinstalling DBine elsewhere, **Update the link**;
- **Remove the command** deletes the link;
- another program already at `/usr/local/bin/dbine` is never replaced.

It can't be installed from the disk image or from a copy macOS runs from a
temporary place (move DBine to Applications first), nor from a development
build or a test instance (its link would replace the app's). A DBine
installed with Homebrew gets the same row. When an administrator has to
make the change, the administrator's shell checks the path again first: it
replaces or removes only a link to a DBine app, and never writes over
something that appeared there meanwhile.

### Windows

The installer puts `%LocalAppData%\DBine\bin` on your user PATH; it holds
`dbine.cmd`, which runs DBine and waits for it. Open a new terminal after
installing, and type `dbine`, not `dbine.exe`: the app's executable is a
windowed program, so the shell wouldn't wait for it or get its exit code.
`dbine` works the same in Command Prompt and PowerShell (`$LASTEXITCODE`).
Updating or reinstalling keeps a single entry (written any way: another
case, a trailing `\`, `%LOCALAPPDATA%\DBine\bin`), and uninstalling removes
every one. If your PATH is too long for the installer to read whole, it is
left as it was: add the folder by hand.

The `.msi` installs DBine for every user, in Program Files: it puts
`C:\Program Files\DBine\bin` on the system PATH and takes it off when
DBine is uninstalled.

**Untrusted arguments:** `dbine.cmd` hands its arguments to DBine through
Command Prompt, which reads `%`, `^`, `&` and quotes in them. A CI job that
passes arguments it didn't write itself (a branch name, a file name from a
pull request) should start the executable directly, with each argument
apart, and wait for it; for example, in PowerShell 7:

```powershell
$psi = [System.Diagnostics.ProcessStartInfo]::new("$env:LOCALAPPDATA\DBine\dbine.exe")
foreach ($a in @('export', '--connection', 'ventas', '--query', $query, '--out', 'ventas.csv')) {
  $psi.ArgumentList.Add($a)
}
$p = [System.Diagnostics.Process]::Start($psi)
$p.WaitForExit()
exit $p.ExitCode
```

### Linux

- The `.deb` and `.rpm` packages (and the AUR's `dbine-bin`) install
  `/usr/bin/dbine`, which is the command.
- AppImage: link it under a name on your PATH, for example
  `ln -s ~/Applications/DBine_<version>_amd64.AppImage ~/.local/bin/dbine`.
- Flatpak: `flatpak run io.addlayer.dbine <command> …`. The sandbox sees only
  your home folder (`--filesystem=home`), so the files you pass must be under
  it.
- Saved passwords live in the Secret Service (GNOME Keyring, KWallet): on a
  server without one, the command can't read them.

## Output

- A word that reads like a mistyped command (`dbine comapre`) gets an error
  with the closest command, and a lone `--json` or a mistyped `--help`
  too; a file name opens DBine, as always.
- By default it prints a human summary. `--json` prints one JSON object
  instead, on a single line, for scripts and CI. Every object has `command`,
  `ok`, `exit` and `warnings`, plus the command's own fields; an error has
  `error` instead.
- The summary goes to stdout; warnings and errors go to stderr. When a command
  ran but failed (a script with errors), its summary goes to stderr too.
- Data rows are printed only by `export --out -`, whose purpose is to write
  them to stdout. Then everything else, the JSON object and errors included,
  goes to stderr, so stdout holds only the data.
- The texts are in DBine's language (Settings › General › Language), else the
  system's. Control characters in names and messages (from a server, a
  snapshot or a repository) are shown escaped, never sent to the terminal.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | It worked. |
| 1 | Differences found: only `compare` with `--fail-on-diff`. |
| 2 | Any error: a usage error, a refusal (a production connection without `--yes-production`), a connection that failed, a script that ended with errors, or an internal error. |
| 130 | An export to a file stopped with Ctrl+C (its temporary file removed). |

## Connections

- `--connection` (and a `conn:` side of `compare`) takes a saved connection's
  name or id, as the explorer shows them. A name matches exactly first, then
  in any case; when several connections share a name, use the id the error
  lists.
- Passwords come from the system keychain, or from the connection's secret
  manager, the way scheduled tasks get them. There is no password option, and
  a connection string (a URL, `Server=…;Password=…`, `host=… password=…`) is
  never accepted nor repeated in an error: a connection that doesn't save
  its password can't be used from the command line. A name with an `@`
  (`ana@prod`) works.
- An SSH server's host key and a secret source's definition are confirmed once
  in the app; the command line can't confirm them.
- After an update, macOS may ask again for access to the keychain. The command
  reads every keychain item the connection needs (its password and other
  secrets, its SSH profile's) before connecting, waits 45 seconds for each
  answer, and then fails: open DBine once and allow access ("Always Allow").
- DBine Enterprise connections are refused, by name or by id: their sign-in
  needs the app window.
- A build with its own identifier (a test instance) reads only its own state
  folder and, unless `DBINE_KEYCHAIN_SERVICE` says otherwise, keychain items
  of its own (the identifier as the service), never the installed app's. Its
  scheduled tasks do the same.

## export

```
dbine export --connection <name|id> [--database <db>] --query <sql|@file> --out <file|-> [--format <format>]
```

Runs the query on a read-only session (a statement that writes fails) and
writes every row of its first result, whatever its size, as the scheduled
export step does.

- `--query @file` reads the query from a UTF-8 file.
- `--out -` writes the rows to stdout; then the summary and any error go to
  stderr.
- `--format`: `csv`, `csv-semicolon`, `csv-excel`, `tsv`, `json`, `jsonl`,
  `sql`, `xlsx` or `xml`, the formats of the app's export. Without it, the
  extension of `--out` decides (`.ndjson` is `jsonl`), and `csv` for stdout.
  Excel needs a file: `--format xlsx --out -` is refused.
- The file is written next to its place under another name, readable only
  by you, synced to disk and moved into place when the export works: one
  that fails, or that you stop with Ctrl+C, leaves what was there untouched
  and no temporary file. It keeps the permissions (and, where it can, the
  owner) of the file it replaces; a new file gets the usual ones. A
  symbolic link at `--out` stays a link: the file it points to gets the
  rows.
- JSON fields: `rows` and `path` (`-` for stdout).

## docs

```
dbine docs --connection <name|id> [--database <db>] [--schema <s>]… --out <file|folder> [--format html|markdown]
```

Writes the database's data dictionary, as Document the database does
([`database-docs.md`](database-docs.md)), in DBine's language.

- `--format`: `html` or `markdown`. Without it, `.md` or `.markdown` in
  `--out` gives Markdown, anything else HTML; the extension is added when
  missing.
- `--out` an existing folder: the file is named after the database (or the
  connection), with `/ \ : * ? " < > |` turned into `_`.
- `--schema` repeated documents only those schemas.
- The notes of the document (what couldn't be read) are printed as warnings.
- JSON fields: `path`, `tables`, `objects` and `notes`.

## snapshot

```
dbine snapshot --connection <name|id> [--database <db>] [--schema <s>]… --out <file>
```

Saves the database's schema, never its data, as a `.dbine-schema.json`
snapshot, the same file the Compare view saves
([`schema-compare.md`](schema-compare.md)). The extension is added when
`--out` lacks it. Without `--schema` the snapshot covers the whole database;
with it, only those schemas, and a comparison against it leaves the others
out. What couldn't be read is printed as warnings and kept in the snapshot.

JSON fields: `path`, `tables` and `objects`.

## compare

```
dbine compare --source <side> --target <side> [--report <file.html|file.md>] [--script <file.sql>] [--include-drops]
              [--apply [--atomic] [--yes-production]] [--fail-on-diff] [--ignore-case] [--ignore-schema] [--ignore-comments]
```

Compares two schemas as expected (`--source`) → actual (`--target`): what to
change in the target so it looks like the source.

**Sides:**

| Side | What it reads |
|---|---|
| `conn:<name\|id>[/<database>]` | a saved connection, live. The database is after the last `/`: a name that holds a `/` and no database ends in `/` (`conn:Prod / EU/`). A connection string is refused. |
| `snapshot:<file>` | a `.dbine-schema.json` snapshot |
| `folder:<dir>` | a scripts folder the generator wrote (its `model.dbine-schema.json`) |
| `git:<project>[@<rev>]:<path>` | a snapshot, or a folder's `model.dbine-schema.json`, in a project's git repository at a revision: a commit hash, a branch, a tag or `HEAD` (the default). The project is its name or id, as in the Projects view. The path is the rest, `:` included. |

- **Reading it:** an object only in the target is *added*, one only in the
  source *removed*, one in both that differs *changed*. Each one is listed,
  then the counts.
- **Scope:** a snapshot or folder that took part of a database (some
  schemas, some objects) is compared only on what it took: what lies outside
  it on the other side is neither added nor removed, and no script drops it.
- **Folders:** a script edited by hand since the folder was written, or one
  that is missing, is a warning (`editado a mano`): the comparison reads the
  folder's model, not the edited script.
- **Git:** the revision is resolved when the command runs; the output records
  the full commit. A revision that git could take as an option is refused
  before git runs.
- **`--report`:** the comparison as a self-contained HTML page or as
  Markdown, in DBine's language, as the Compare view's report.
- **`--script`:** the script that makes the target like the source, in the
  target's engine, whatever the target is (a snapshot's or folder's engine
  too). Without `--include-drops` it doesn't drop what only the target has,
  and says so in a comment.
- **`--apply`:** runs that script on the target, which must be `conn:`. It
  stops at the first error. With `--atomic`, all or nothing where the engine
  runs structure statements inside a transaction (SQLite, PostgreSQL, SQL
  Server…; engine-support lists them); on an engine without manual
  transactions it is refused, and on one whose structure statements commit
  by themselves it warns. A production target needs `--yes-production`.
- **Exit code:** 2 on any error (a failed `--apply` included); otherwise 1
  with `--fail-on-diff` when there are differences, else 0. The differences
  are the ones found before applying.
- **Options:** `--ignore-case` matches names in any case, `--ignore-schema`
  pairs by name only (one schema against another), `--ignore-comments`
  leaves comments out.
- JSON fields: `source` and `target` (`kind`, `label`, `driver`, `database`,
  `path`, `commit` for a git side, `taken_at`…), `differences`, `added`,
  `removed`, `changed`, `equal`, `items` (`kind`, `key`, `status`: `added`,
  `removed` or `changed`), and when asked `report` (its path), `script`
  (`path`, `statements`, `warnings`) and `applied` (`done`, `failed` with its
  `index` and `message`, `rolled_back`).

## run

```
dbine run --connection <name|id> [--database <db>] --file <script|-> [--atomic] [--yes-production]
```

Runs a script (`-` reads it from stdin) the way a scheduled script step does:
statement by statement as the editor's Auto mode splits it, each one
committed, stopping at the first error. It never prints a result's rows:
only how many statements ran, the rows they affected, the server's messages
and the errors.

- **Destructive statements:** after the run it lists every DROP, TRUNCATE,
  and UPDATE or DELETE without WHERE in the script, each with what became of
  it: run, failed, not run (after the error), rolled back (`--atomic` undid
  it), or unconfirmed (it ran, and whether it was undone isn't known).
- **`--atomic`:** all or nothing. The script runs in one transaction that is
  committed only when every statement worked, and rolled back otherwise.
  - Only engines with manual transactions take it
    ([`engine-support.md`](engine-support.md#command-line-dbine)); on the
    others it is refused before connecting.
  - A script that controls the transaction by itself (`BEGIN`, `START
    TRANSACTION`, `COMMIT`, `ROLLBACK`, `SAVEPOINT`, `SAVE TRAN`, `PREPARE
    TRANSACTION`, `COMMIT`/`ROLLBACK PREPARED`, MySQL's `LOCK TABLES`, and
    `autocommit` or `IMPLICIT_TRANSACTIONS` anywhere), that holds a
    statement that can't run inside a transaction (`CREATE` or `DROP
    DATABASE`, `VACUUM`, `ALTER SYSTEM`, `CREATE INDEX CONCURRENTLY`,
    SQLite's `ATTACH`…), or, on MySQL and MariaDB, code in a versioned
    comment (`/*! … */`, which runs but can't be read beforehand), is
    refused before anything runs, with the line that stops it.
  - On SQL Server the transaction opens before the first statement, so a
    statement that implicit transactions don't open one for (a bare `EXEC`,
    `BULK INSERT`…) is inside it too.
  - A statement counts as rolled back only when nothing committed it: the
    session says after each statement whether its transaction is still
    open, where the engine tells. On many engines (MySQL, MariaDB and Oracle
    among them) each structure statement commits by itself, and what ran
    before it, even when it then fails: the command warns about it, and
    there an UPDATE or DELETE counts as rolled back only when every
    statement after it, up to the one that failed, was plain data.
    engine-support lists where structure statements are rolled back too.
  - A procedure can commit: on every engine, what ran up to a `CALL`, an
    `EXEC` or an Oracle `BEGIN … END` block is unconfirmed. So is what ran
    before a failure that ended the transaction by itself (a deadlock, SQL
    Server's `XACT_ABORT`).
  - Tables that don't support transactions (MySQL's MyISAM, MEMORY…) can't
    be rolled back, and the command can't tell them apart: a change to one
    stays, even when the summary says the script was undone.
  - The summary says whether the whole script was undone, part of it stayed
    applied, or it can't be told.
- Any statement error exits with code 2, with the summary.
- JSON fields: `statements`, `affected`, `errors` (`line`, `message`),
  `messages`, `destructive` (`keyword`, `line`, `statement`, `status`:
  `ran`, `failed`, `not_run`, `rolled_back` or `unknown`), `atomic` and,
  with it, `committed` and, after a rollback, `undone` (`all`, `part` or
  `unknown`).

## Production

A database is production as in the app: its connection has one of the tags
`prod`, `production`, `prd`, `produccion` or `producción`, in any case, or a
project binds one of its environments to that connection and database and
the project's `.dbine.json` marks that environment `confirm_run`
([`projects.md`](projects.md)). Without `--database`, and for an
environment bound without a database, that's the connection's own database;
names match as they are written.

- `dbine run` on a production connection first asks the connection what the
  script changes, with the same classification as the editor's production
  confirmation (it reads the script, never runs it). A script that only reads
  runs. One that changes data or structure (a write after a read included;
  commented-out code doesn't count) is refused with exit code 2 and the list
  of what it changes, and nothing runs. `--yes-production` runs it.
- `dbine compare --apply` on a production target lists the statements it
  would run (the destructive ones marked) and runs none of them without
  `--yes-production`.
- `--yes-production` is only taken by `run` and `compare --apply`.

## Coming later

`dbine format` (format SQL files) and `dbine datagen` (generate test data) are
listed in the help and answer "coming in a later version" with exit code 2.

## Limits

- It runs where DBine is installed: it is the app's executable.
- On Linux it needs the app's libraries (webkit2gtk, gtk3) even though it opens
  no window, so it doesn't fit minimal CI containers.
