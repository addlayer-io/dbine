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
build. A DBine installed with Homebrew gets the same row.

### Windows

The installer puts `%LocalAppData%\DBine\bin` on your user PATH; it holds
`dbine.cmd`, which runs DBine and waits for it. Open a new terminal after
installing, and type `dbine`, not `dbine.exe`: the app's executable is a
windowed program, so the shell wouldn't wait for it or get its exit code.
`dbine` works the same in Command Prompt and PowerShell (`$LASTEXITCODE`).
Uninstalling removes the folder from the PATH. If your PATH is too long for
the installer to read whole, it is left as it was: add the folder by hand.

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
  system's.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | It worked. |
| 1 | Differences found: only `compare` with `--fail-on-diff`. |
| 2 | Any error: a usage error, a refusal (a production connection without `--yes-production`), a connection that failed, or a script that ended with errors. |

## Connections

- `--connection` (and a `conn:` side of `compare`) takes a saved connection's
  name or id, as the explorer shows them. A name matches exactly first, then
  in any case; when several connections share a name, use the id the error
  lists.
- Passwords come from the system keychain, or from the connection's secret
  manager, the way scheduled tasks get them. There is no password option, and
  a connection string is never accepted: a connection that doesn't save its
  password can't be used from the command line.
- An SSH server's host key and a secret source's definition are confirmed once
  in the app; the command line can't confirm them.
- After an update, macOS may ask again for access to the keychain. The command
  waits 45 seconds for an answer and then fails: open DBine once and allow
  access ("Always Allow").
- DBine Enterprise connections are refused, by name or by id: their sign-in
  needs the app window.
- A build with its own identifier (a test instance) reads only its own state
  folder, never the installed app's.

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
- An export that fails leaves no file behind.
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
  it), or unconfirmed (an engine that takes the whole script at once, when
  something failed). Where structure statements commit by themselves, an
  UPDATE or DELETE counts as rolled back only when no structure statement ran
  after it.
- **`--atomic`:** all or nothing. The script runs in one transaction that is
  committed only when every statement worked, and rolled back otherwise.
  Only engines with manual transactions take it
  ([`engine-support.md`](engine-support.md#command-line-dbine)); on the
  others it is refused before connecting. On many of them (MySQL, MariaDB
  and Oracle among them) each structure statement (CREATE, ALTER, DROP…)
  commits by itself, so what ran before one isn't undone: the command warns
  about it, and engine-support lists where they are rolled back too.
- Any statement error exits with code 2, with the summary.
- JSON fields: `statements`, `affected`, `errors` (`line`, `message`),
  `messages`, `destructive` (`keyword`, `line`, `statement`, `status`:
  `ran`, `failed`, `not_run`, `rolled_back` or `unknown`), `atomic` and,
  with it, `committed`.

## Production

A connection is production when it has one of the tags `prod`, `production`,
`prd`, `produccion` or `producción`, in any case.

- `dbine run` on a production connection first asks the connection what the
  script changes, with the same classification as the editor's production
  confirmation (it reads the script, never runs it). A script that only reads
  runs. One that changes data or structure (a write after a read included;
  commented-out code doesn't count) is refused with exit code 2 and the list
  of what it changes, and nothing runs. `--yes-production` runs it.
- `--yes-production` is only taken by `run` (and `compare --apply`).

## Coming later

`dbine format` (format SQL files) and `dbine datagen` (generate test data) are
listed in the help and answer "coming in a later version" with exit code 2.

## Limits

- It runs where DBine is installed: it is the app's executable.
- On Linux it needs the app's libraries (webkit2gtk, gtk3) even though it opens
  no window, so it doesn't fit minimal CI containers.
