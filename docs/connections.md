# Connections

## On connect

The **On connect** tab of the connection form keeps statements that every
new session of the connection runs before anything else. Each query tab,
the explorer, MCP clients and the AI assistant open sessions of their own,
and each one runs them when it opens. Typical uses: a `search_path`, a role,
a time zone, `ALTER SESSION` settings, a default database, or DuckDB
attaching another database (a remote DuckDB server through Quack,
PostgreSQL, MySQL, SQLite) so the connection works on it.

Engines that keep no session between statements (HTTP APIs where each
request stands alone, and a few others) don't have the tab: the list and the
reasons are in [engine-support.md](engine-support.md#on-connect).

### Writing it

Type the statements in the engine's own language, separated as the editor
separates them (`;`, `GO` on SQL Server, `/` after an Oracle PL/SQL block,
one command per line on Redis). **Add…** lists the engine's templates: some
open a small form (a server, a schema, a time zone), others add ready text.
A template writes names as they are and texts as the engine's string
literals, so a value typed in its form can't change the statement. A
template that needs a secret (a token, a password) asks for a variable's
name and writes `${NAME}`.

A statement that chooses where the session lands (`USE db`, Redis
`SELECT n`, MongoDB `use db`, Cypher `:use db`) runs only in sessions
opened without a database. The explorer opens the database the connect
session landed on, and a session opened for one database (an explorer
node, a tab on it) stays there. After DuckDB's Quack template
(`ATTACH … AS remote; USE remote`), the explorer, completion and the catalog
read the remote database.

### Variables

`${NAME}` is a variable: letters, digits and `_`, starting with a letter or
`_`. The text is kept as written, with `${NAME}`; values are put in only
when a session opens, and only in the statement sent to the server.
Every variable the text uses gets a row in **Variables**, where its value
comes from:

- **Keep in the keychain**: typed in the form, kept in the computer's
  keychain in an item of its own. It's never in the connection's settings,
  and the cloud backup doesn't carry it.
- **Ask every time**: asked when connecting, kept in memory until
  disconnecting.
- **Environment variable**: read from DBine's environment when the session
  opens.
- **A command or a secret manager** (1Password, HashiCorp Vault, AWS,
  Azure, Google…): the same sources as secret fields
  ([secret-sources.md](secret-sources.md)), with their confirmation.

**The literal rule.** `${NAME}` is written as **one string literal** of the
engine's language, with the driver's own quoting (the same quoting as
notebook parameters): `'it''s'` in SQL, `N'…'` on SQL Server, a JSON string
on MongoDB, a quoted argument on Redis. No value can end the literal and
add a statement or a comment. A placeholder inside quotes is refused when
the text is saved: write `SET a = ${X}`, not `SET a = '${X}'`. A placeholder
inside a comment is left as it is.

`${raw:NAME}` writes the value as it is, for places a literal can't go (a
number, an identifier). It takes only letters, digits, `_` and `.`: a value
with anything else (a quote, a space, `;`, a comment) refuses the
statement.

Values never show in the query history, the logs, an error (a server
error that quotes the value shows `${NAME}` instead), MCP, the AI
assistant's context or DBine Enterprise's audit. All of these see the text
with `${NAME}`.

### Text that comes from somewhere else

A setup that arrives by cloud sync, a backup restore or an import doesn't
run until it's confirmed on this computer. Connecting shows the exact text
and where each variable comes from. The confirmation is bound to a hash of
that text and those sources, so a changed text asks again. A setup typed or
edited in this computer's form counts as confirmed, unless the connection
it was loaded from (or copied from) had an unconfirmed one.

### Read-only connections

On a read-only connection the setup may hold only session statements:
`SET` of the session, `USE`, `ALTER SESSION`, DuckDB's
`ATTACH … (READ_ONLY)`, `INSTALL`/`LOAD` and temporary secrets, and a few
more per engine ([engine-support.md](engine-support.md#on-connect)).
Anything that writes, or that changes the transaction or read-only mode,
refuses the connection and names the statement. The Quack template adds
`READ_ONLY` on read-only connections.

### When a statement fails

The session isn't opened: no half-set session is left. The error's first
line, the one the explorer and the form's test show, says why in plain
words and which statement: "No responde el servidor localhost:9494
(sentencia 3, ATTACH)", "El servidor rechazó el token o la contraseña
(sentencia 3, ATTACH)". A server that doesn't answer or can't be found,
refused credentials and an extension DuckDB couldn't download (with a
pointer to the extension repository below) have a sentence of their own;
any other cause is the engine's message, shortened. The rest of the error
shows the statement as written, with `${NAME}`, and the engine's whole
message, with any value taken back out. Values asked for the run are asked
again on the next try.

### DuckDB's extension repository

`INSTALL` downloads DuckDB extensions from DuckDB's repository on the
internet. Behind a firewall, or where that site is blocked, set the DuckDB
connection's "Extension repository" (Advanced tab, on DuckDB and on data
file connections): an `http://` or `https://` address, or a folder with its
full path, laid out as DuckDB's repository (`<version>/<platform>/<name>.duckdb_extension`).
Every session of the connection sets it before anything else, the On
connect statements included, so their `INSTALL`, yours, and the ones DBine
runs for that connection (vector indexes, spreadsheets) all read from there.
Empty, the connection uses the one in Settings › General › DuckDB extension
repository ([Extension repository](results-store.md#extension-repository)),
and with none there, DuckDB's own; DBine Enterprise connections keep what
the company's console sets. It sets both
`custom_extension_repository` and `autoinstall_extension_repository`; both
are settings of the open database, so other connections to the same file
open at the same time see them too.

### When the connection drops

A session with a setup is never put on a new connection without it. When
the server ends it (a restart, a killed session, a network cut), the
statement that finds it broken fails as a lost connection and DBine opens
a new session, with the setup, for the next run. Run the statement again.

### Limitations

- Scheduled tasks and the command line run the setup too. A variable set to
  "Ask every time" can't be asked there, so the run fails and says which
  variable it needs.
- DBine Enterprise's managed connections don't run a local setup. The
  company sets their setup in the Enterprise console, and DBine Bastion runs
  it on each session before handing it over, with the same rules (from the
  `dbine-session-setup` crate). Its values come from the console, plus
  `${DBINE_USER}`: the email of the person connecting.
