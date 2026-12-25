# Troubleshooting and logs

When something fails, DBine's own logs usually say why: a driver that didn't
start, a connection refused, a panic. **Settings › Logs** shows them inside
the app, so they can be read, filtered and attached to a report
([`feedback.md`](feedback.md)) without looking for the folder.

## Where the logs are

The logs live in the `logs` folder next to DBine's state
([`identifier-migration.md`](identifier-migration.md)):

| System | Folder |
|---|---|
| macOS | `~/Library/Application Support/io.addlayer.dbine/logs` |
| Windows | `%APPDATA%\io.addlayer.dbine\logs` |
| Linux | `~/.config/io.addlayer.dbine/logs` |

- `app.log.<date>`: one file per day (UTC), written by the app and by the
  scheduled tasks the system runs in the background. Every line is
  `<timestamp> <LEVEL> <target>: <message>`.
- `app.log`: the panics, written directly when the process crashes
  (`<timestamp> [PANIC] …`).
- The drivers that run in their own process (downloadable drivers) write to the
  same files: what they print is logged under the `dbine_plugin` target, as
  `[<package>] <line>`. The interface's errors are logged under the `ui`
  target.

The level written is `info` and above. To write more (for example while
reproducing a problem), start DBine with `RUST_LOG=debug` (or
`RUST_LOG=info,dbine_lib=trace`).

## Settings › Logs

- **File:** the log files, the one in use first, with their size and date.
- **The newest entries first.** DBine reads the file from its end, a page at a
  time; **Load earlier** reads the page before. A large file is never loaded
  whole.
- **Follow:** while the section is open, the new entries appear as DBine
  writes them; following the file in use moves on to the next day's file when
  it starts. It stops when the section or Settings is closed.
- **Filters:** by level (errors only, warnings and errors, … all levels), by
  source (the app, the interface, every driver or one driver package) and by
  text (any line of the entry, case-insensitive). The filters apply to the
  entries loaded; load earlier ones to search further back.
- **Multi-line entries:** a line that doesn't start with a timestamp (a stack
  trace, a long error) stays with the entry above it, and is filtered, selected
  and copied with it.
- **Copy selection:** click an entry, Shift+click a range, ⌘/Ctrl+click to add
  or remove one, ⌘/Ctrl+A for every visible entry; **Copy selection** (or
  ⌘/Ctrl+C) copies them as they are in the file, oldest first.
- **Export…:** **This whole file** saves the selected file complete, not only
  what is loaded on screen; **All files (.zip)** saves every log file in one
  zip. Both through the system's save dialog.
- **Open folder:** the logs folder in the system's file manager.

## What the logs hold

The logs hold DBine's own events and errors. Connection passwords, tokens and
other secrets are never written to them, and neither are query results. The
viewer shows the files as they are and adds nothing to them. Nothing leaves the
computer unless the user exports it.

The viewer only reads files directly inside the logs folder: the interface
names a file, never a path, and DBine refuses anything outside the folder,
links included.

## Commands

See [`api-commands.md`](api-commands.md#logs-troubleshootingmd).
