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

## Coming later

`dbine format` (format SQL files) and `dbine datagen` (generate test data) are
listed in the help and answer "coming in a later version" with exit code 2.

## Limits

- It runs where DBine is installed: it is the app's executable.
- On Linux it needs the app's libraries (webkit2gtk, gtk3) even though it opens
  no window, so it doesn't fit minimal CI containers.
