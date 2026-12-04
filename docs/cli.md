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

## Coming later

`dbine format` (format SQL files) and `dbine datagen` (generate test data) are
listed in the help and answer "coming in a later version" with exit code 2.

## Limits

- It runs where DBine is installed: it is the app's executable.
- On Linux it needs the app's libraries (webkit2gtk, gtk3) even though it opens
  no window, so it doesn't fit minimal CI containers.
