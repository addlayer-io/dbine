# Scheduled tasks

A task runs on its own, at the time you choose, **with DBine closed**: it runs
a script, exports a query, compares two schemas, makes a backup, documents a
database, runs a notebook, has an AI agent check or change your databases, or
sends an email or a message, and notifies you with a system notification.

## Where it is

The alarm clock icon in the activity bar opens **Scheduled**, which holds the
tasks described here. The jobs each database server runs on its own are in the
explorer, under the connection's **Management** node
([server jobs](server-jobs.md)).

- **+** on **In DBine** creates a task and opens it in its own tab.
- Right-click on a task: **Open**, **Run now**, **Enable** / **Disable** and
  **Delete**. When you delete a task, it stops running and its history is
  erased.
- The list shows the next run, the result of the last one and, when it
  applies, **Not scheduled in the system** or **There are unapproved
  changes**.

## The task

A task has:

- a **name**;
- **Active**: if it is disabled, it is not scheduled in the system;
- **When**;
- **Notify**;
- a list of **Steps**, which run in order.

### When

The time is local, in `HH:MM` format.

- **Every day** at `HH:MM`.
- **Some days** of the week at `HH:MM`.
- **Once a month**: on day 1 to 28 of each month at `HH:MM`.
- **Every few minutes**: minimum 5.

### The steps

Each step has an optional name and what to do if it fails:

- **If it fails, stop the task** (the usual choice): the following steps do
  not run.
- **If it fails, continue with the next one.**

The run ends in one of three states:

- **OK**: all the steps finished fine.
- **With errors**: a step failed and the others went on.
- **Failed**: the task stopped at a step that failed, or could not start.

Steps can be moved up, moved down and removed.

#### Only if…

In the configuration of **any** step, the task engine understands an **Only
if…** condition:

- **Always** (the usual choice).
- **A previous step raised an alert:** the step runs only if some previous
  step raised a warning. Today it is raised by the **schema comparison** when
  it finds differences.
- **A previous step failed:** the step runs only if some previous step failed
  and the task went on.

When the condition is not met, the step **does not run** and is left in the
history as **OK**, with the summary "Not run: no previous step had alerts"
(or "…failed"). For a step to run after a failure, the step that fails must
be set to **If it fails, continue with the next one**: if it stops the task,
the following ones are never evaluated.

Today the interface offers **Only if…** in the **Send an email** and **Send a
message** steps.

## Step types

### Run a script

Runs on a connection › database. The script is split into statements the same
way as in the editor ([`script-execution.md`](script-execution.md)).

- **Each statement is committed**, regardless of the connection's autocommit
  option.
- **Continue with the next statement if one fails**: optional. If any
  statement fails, the step fails anyway, and the error is left in the
  history.
- Produces `statements`, `affected` and `errors`.

### Export to file

Writes the result of a query to a folder, with the **File name** you choose
(the extension is added automatically). Formats: CSV, CSV with semicolon, CSV
for Excel, TSV, Excel (.xlsx), JSON, JSON Lines, XML and SQL (INSERT). The
options are those of the export dialog (for example, **Column names in the
first row**).

- **It always runs read-only**, even if the connection allows writing.
- If it fails or is cancelled, the half-written file is deleted.
- Produces `file` and `rows`.

### Compare schemas

Compares a **Reference database** with a **Database to compare**, with the
options **Ignore case**, **Match without the schema**, **Ignore comments** and
**Include drops** (the ones in [`schema-compare.md`](schema-compare.md)).

The reference can also be a schema snapshot, a scripts folder DBine
generated, or either of them at a commit, branch or tag of a project: a
nightly check of a database against what's committed. A snapshot's or
folder's path takes the [variables](#variables) (`{date}`…). The scripts of a
folder that were edited by hand or are missing are listed in the step's
messages, and what lies outside the snapshot's scope is never dropped.

- If they are equal, the step finishes fine and writes nothing.
- If they differ, it **saves in a `.sql` file the sync script** that would
  leave the database to compare like the reference one, and raises a warning
  (see [Notify](#notify)).
- **The script is never run.** Reviewing it and applying it is a person's
  decision.
- Without **Include drops**, the objects that exist only in the database to
  compare are not dropped: the script mentions them in a comment.
- Produces `differences` and, if there were differences, `file`. With a git
  reference, also `source_commit`: the full hash it was compared at.

### Save a schema snapshot

Saves a database's schema (tables, views, routines…, never data) as a
`.dbine-schema.json` snapshot in the folder, with the file name's
[variables](#variables): what a later **Compare schemas** step, or the
**Compare schemas** view, checks against.

- Produces `file`, `tables` and `objects`. What couldn't be read goes to the
  step's messages.

### Backup

- **Engine backup:** the engine's own backup, with the same options as the
  **Backups** tab ([`backups.md`](backups.md)). It runs the engine's script on
  the server; the files end up where the server leaves them.
- **DBine copy:** a script with the structure and, if **With data** is
  checked, the rows, like the one in the **Backups** tab. It is saved in a
  **Folder**, with the **File name** you choose.

Engines without backups of their own offer only the DBine copy, so any engine
can be backed up.

The **secret** options of an engine backup (for example, an encryption
password) **are stored separately, in the system keychain**, never in the
task. When you reopen the task the field is empty and says **Stored
separately, in the keychain**; if you leave it empty, the password that was
already there is kept.

The copy produces `file` and `rows`.

### Document the database

Writes the data dictionary of a connection › database to a **Folder**, with
the **File name** you choose (the extension is added automatically: `.html`
or `.md`). It has the same options as **Document the database…** in the
explorer ([`database-docs.md`](database-docs.md)): the **Format** (HTML or
Markdown), the **Schemas** (empty, all) and what to include (tables, views,
routines, triggers, other objects, source code, indexes, foreign keys,
dependencies and diagram).

- It reads the database in a **read-only session**, so it does not ask for
  approval.
- What the engine does not have or cannot be read does not make the step
  fail: it is left as a note in the document and in the history.
- Produces `file` and `tables`.
- If the task does not send its texts, the document comes out in Spanish.

### Run a notebook

Runs a saved notebook ([`notebooks.md`](notebooks.md)) from top to bottom,
as **Run all** does in its tab, and stops at the first cell that fails. With
**Send an email** after it, a notebook becomes a periodic report.

- **Notebook:** the `.ipynb` file, standalone or inside a project (a
  project's notebook uses that project's environments, as in the app).
- **Cells:** the step's editor reads the notebook and lists where each SQL
  cell runs on this machine. A connection name the file uses that no local
  connection has, or that several share, is chosen here; the step stores
  only that choice (the connection's id), never hosts or credentials.
- **Parameters:** the values for the parameters the notebook declares
  ([notebooks.md](notebooks.md#parameters)), with [variables](#variables).
  A parameter without a value takes its default; a required one with
  neither fails the run before any cell runs, and so does a value for a
  parameter the notebook doesn't declare. Each value is bound by the driver
  or written as the engine's literal, and each result records the values
  that produced it.
- **Executed notebook:** a copy with this run's results: **Don't save it**,
  **Next to the original** or **In a folder**, named **File name** (default
  `{notebook}-{datetime}`, `{notebook}` being the notebook's name without
  the extension). It keeps the preview limits of **Settings › Notebooks**
  and the notebook's own **Don't save result** / **Save without results**,
  as the app's save and export do. The original is never written: a copy
  that would have its name fails the step.
- **Export:** **HTML** or **Markdown**, as the notebook's export in the app,
  to the **Folder** chosen (empty: where the copy goes, else next to the
  notebook). **Charts are not in a scheduled export:** the app's window
  draws them and a task has none; where a cell has a chart, the export says
  *"Los gráficos se incluyen al exportar desde la app."* Tables, text and
  messages are all there.
- Produces `file` (the export, else the copy), `html` (the HTML export),
  `markdown` (the Markdown export), `notebook` (the copy) and `cells` (the
  cells that ran). The next **Send an email** attaches `{steps.N.file}` or
  `{steps.N.notebook}`, and can put `{steps.N.html}` as its HTML body.
- If a cell fails, the copy and the export are still written (with the
  error under that cell; the cells after it have no result, so nothing old
  passes as new) and the step fails with the cell and the reason.

How cells run:

- **Connection cells** run on sessions kept per connection and database for
  the whole run (a transaction a cell opens stays open for the next ones,
  as in the tab; one still open at the end is rolled back when the session
  closes), split as the editor's Auto mode does, each statement committed.
  The cells that write (the ones the task's approval covers) run on a
  writable session of their own; every other cell runs on a **read-only**
  session, so a cell that reads as harmless (a function with side effects,
  `USE other`) can neither change data nor move the approved writes to
  another database. The two never share state (temporary tables, `USE`,
  `SET`). The connection's **read-only** setting holds.
- **Parameters:** each result keeps its statement with the `{{markers}}`,
  as in the tab; a credential parameter's value is never written to the
  copy or the export, and the approval's fingerprint covers the cell's
  source and the other parameters' values, never a credential's.
- **DataFrame SQL cells** run as in the app: the same DuckDB lockdown, the
  same refused statements, the same row cap per DataFrame (**Settings ›
  Notebooks**) and the same always-blocked folders. Their sources are the
  cells above, with the rows of their run in this task when complete, else
  their query run again read-only.
- **Credentials** come from the connections, as in the app: the keychain or
  the connection's secret manager. Nothing new is stored. A secret-source
  definition not yet confirmed on this computer fails the cell with the
  usual message (open DBine and connect once to confirm it).

Nobody is there to answer, so the step **never asks**:

- **Files:** a DataFrame SQL cell reads only the files this notebook may
  **always** read on this machine (**Permitir siempre** in the app, see
  [Approving the files a notebook reads](notebooks.md#approving-the-files-a-notebook-reads)).
  Any other file fails the cell with the list of files to approve from the
  app, and nothing is read. The step's editor lists those files beforehand,
  with **Open the notebook** to run that cell in the app and allow them.
- **Confirmations:** in the app, an environment with confirmation
  (`confirm_run`) asks before running, and connections tagged as production
  are marked PROD. A task can't confirm, so each of those connections and
  databases that the notebook uses needs the opt-in **Permitir ejecutar en
  <target> sin confirmar** in the step; without it, the cell fails. A
  DataFrame SQL cell that loads a source from one of them needs it too.
- **Changes:** cells whose SQL changes data or structure (on connections
  that aren't read-only) join the task's approval, like **Run a script**:
  saving shows each one with its cell, and the task doesn't run them until
  approved. The approval covers the notebook as it is: editing one of those
  cells in the notebook voids it (see [Changes are approved](#changes-are-approved)).
- **Write cells** (cells that write a DataFrame to a table) run only when
  the step authorizes each one, as the editor shows it: the cell, its target
  (`Ventas prod › ventas › dbo.resumen`, with "(nueva)" when it creates the
  table) and its mode with its keys (`upsert: id`). A change in any of them
  voids the authorization; an unauthorized write cell fails the step at that
  cell and writes nothing. An authorized one writes as the app does (the
  same plan, token and transaction; see
  [notebooks.md](notebooks.md#writing-a-dataframe-to-a-table)) without the
  confirmation dialog, which the authorization stands for; a target that is
  production or asks before running needs the step's opt-in for it as
  well, its DataFrame reads only files with "Permitir siempre", and a
  read-only connection is refused.
- The opt-ins and authorizations are stored in the task (this machine's
  state); the MCP server and the assistant have no tools for scheduled
  tasks (an [AI agent step](#ai-agent) can't edit them either), and the phone
  app can only run a saved task, never edit it.

### AI agent

An AI model does a job on the connections you choose, with DBine's own tools,
and leaves a report: compare a migration's source and target every night and
raise an alert only if they differ, check the quality of critical tables after
each load, or read what an export left and summarize it for the mail that
follows.

- **Provider and model:** any of the [assistant's](ai-assistant.md#providers):
  the built-in model, Ollama, LM Studio, Claude Code, Codex or an API key.
  Claude Code and Codex run with the user's own account and get no tools or
  MCP servers of their own: DBine runs the tools and answers them, as in the
  chat (`src-tauri/src/commands/ai_loop.rs`, the same loop).
- **What it has to do:** the prompt, with the task's [variables](#variables)
  (`{date}`, `{task}`, `{steps.1.file}`…). `{results}`, `{alerts}` and an
  earlier agent's `{steps.N.answer}` stay as written: they're database text.
- **Connections it may use:** one or more, and for each, optionally, the
  databases. The agent sees nothing else: `list_connections` lists only
  these, and a call to another connection or database is refused and the
  agent told so. **Databases the agent may use**, below, says how a list of
  databases is kept.
- **Reads:** the structure always (databases, objects, columns, indexes and
  their usage). Rows (`sample_rows`, `run_query`, `explain`) with a local
  model; with a remote one (Claude Code, Codex, an API key) only with
  **Allow sending data to the provider**, off by default: off, it gets the
  structure only, as in the chat, and the data tools aren't offered.
- **Allow changes (writes and DDL):** off by default. On, the agent also gets
  `execute` and the editor warns what it means. A read-only connection or one
  with a production tag is never changed. A remote model that may not receive data
  only learns whether a change worked: not the rows it returned, not how many
  it changed, and not the engine's error. Those stay in the MCP activity.
- **Limits:** at most **30** tool calls, **15 minutes**, and **10 minutes** of
  wait for each approval, by default. Asking for more calls than allowed, not
  finishing in time or a provider error **fails the step**; **If it fails**
  decides what follows, as for any step.
- **Only if…:** as for any step (see [above](#only-if)).
- **Folder and file name:** where the report goes (`.md`).

**Approvals.** The task's saved approval (see
[Changes are approved](#changes-are-approved)) can't cover the agent: its SQL
isn't known before it runs. The **AI approval setting** decides instead
(Settings › AI, [ai-assistant.md](ai-assistant.md#approvals)), for the changes
and for the reads the server can't enforce as read-only:

| | Approval on (default) | Approval off |
|---|---|---|
| Run in DBine (**Run now**, the phone app) | DBine's approval dialog, worded as the task's, plus a system notification; it waits up to the step's limit and is rejected after it | Runs without asking |
| Run by the system scheduler, DBine open | The same dialog in the open DBine, plus a system notification, asked through the state store (below); it waits up to the step's limit and is rejected after it, or at once if DBine closes meanwhile | Runs without asking |
| Run by the system scheduler, DBine closed | **Refused at once**: there is nobody to ask | Runs without asking |

A refused call doesn't run: the agent is told and goes on, and the step lists
each refusal in its messages and in the report. Saving a task whose agent may
make changes says this. **Approve all** in the dialog covers the rest of that
run only.

**Databases the agent may use.** The database a call names only picks the
session it runs in. On many engines code run there can still reach another
database: `rrhh.empleados` on MySQL, MariaDB, ClickHouse or Cassandra,
`rrhh.dbo.empleados` or `USE rrhh` on SQL Server, `rrhh.public.t` on
Snowflake, Databricks or Trino, another attached database on DuckDB,
`SELECT 3` on Redis, `use rrhh` in MongoDB, `USE rrhh` in Neo4j, a bucket in
Flux. So when a step lists databases, DBine reads the code of every
`run_query`, `explain` and `execute` (`src-tauri/src/mcp/scope.rs`) the way
the engine resolves names:

- Code that names a database outside the list, or switches to one (`USE`,
  `SELECT n` or `RESET` on Redis, `ALTER SESSION SET CURRENT_SCHEMA`), is
  **refused** before anything connects, and the agent is told which
  database. MySQL's and MariaDB's versioned comments (`/*! … */`,
  `/*M! … */`) may run on the server, so a database named in one counts;
  MongoDB and Redis code is read the way their drivers read it.
- Code DBine can't read with confidence **waits for the user's approval**,
  whatever the approval setting, and with DBine closed it is refused: dynamic
  code (`EXEC (…)`, `sp_executesql`, `PREPARE`, `EXECUTE IMMEDIATE`,
  `DO` blocks), object names inside strings (`OPENQUERY`, `dblink`,
  ClickHouse's `remote` or `dictGet`, Snowflake's `IDENTIFIER`), a database
  link or a linked server, a name it can't tell from a database (a DuckDB
  `x.table`, an Oracle `package.function`, `SHOW TABLES FROM x`, an `a.b`
  in a list it can't tell tables from columns in), any versioned comment
  (whether the server runs one depends on its version and kind, and on
  other engines it is a plain comment) and TiDB's `/*T! … */` ones, MongoDB
  code the shell wouldn't parse, Redis scripts, functions and `FLUSHALL`,
  and the engines whose code it doesn't read for this
  (Couchbase, Drill, IoTDB, Informix, and the JSON-based engines other than
  MongoDB). Writing the names of the step's own databases, or none, avoids it.
- On MySQL, MariaDB and ClickHouse, `information_schema` and `system` are
  databases of their own, and they describe every database: the agent reads
  its databases' structure with `list_objects` and `describe_object` instead.
- On PostgreSQL, `schema.table` is the current database's: only a
  three-part name names a database. DAX, Cosmos DB and OrientDB queries can't
  reach another database, so the database argument is the whole boundary.
- Views, procedures and functions run with whatever their definition reads:
  a list of databases limits what the agent names, not what objects of those
  databases were written to reach. The connection's login is what limits that.

**How a scheduled run asks the open DBine.** The system scheduler's run is a
process of its own (see [below](#how-it-runs-with-dbine-closed)), so it asks
through the state file, as cancelling a run does
(`src-tauri/src/mcp/relay.rs`):

- While DBine is open it holds an operating-system lock on `gui.lock`, next
  to the state file. A run counts DBine as open while that lock is held.
  Nothing is written or timed for it, and the system frees it when DBine
  closes or crashes.
- The run writes each request (the task, the connection and database, the
  kind, the exact code and when it ends) under
  `local.approval-request.<id>`, and checks `local.approval-answer.<id>`
  every second until the step's wait ends.
- DBine checks for requests every second, shows each in its approval dialog
  and writes the answer back. It checks only while an enabled task has an AI
  agent step (the only kind of step that asks), or a run of a task with one
  is still going (the task was disabled or deleted while it ran). It looks
  again whenever a task or a run is saved or deleted; otherwise it doesn't
  read the state file at all.
- The run removes both entries once it has the answer, gives up or stops.
  What a process that died left is removed by age: a request a minute past
  its end, an answer a minute old.
- These entries are machine-local, never part of a backup or of cloud sync,
  and the windows aren't told of them.

**Log.** Every call goes to the MCP activity (Settings › MCP › Activity) as
**Task “name”**, with how it was allowed, and each run is a
[session](mcp.md#sessions) of its own that can be opened as a notebook.

**Report.** A Markdown file with the task, the step and the start time, the
agent's final answer, the alerts it raised and every tool call with its
connection, database, result and duration. The answer is written in DBine's
interface language.

**Alerts.** The agent can call `raise_alert` with a reason: the step gets an
alert ("El agente avisó: …"), so the task notifies with **If it fails or finds
differences**, and the later steps with **Only if… A previous step raised an
alert** run.

It produces `file` (the report), `answer` (the final answer, for a later mail
or message: like `{results}`, it's left as written anywhere else), `calls`
and `refused`.

### Send an email

Sends an email with the server configured in
[**Settings › Mail**](#settings--mail).

- **To** and **CC**: addresses separated by commas, semicolons or lines.
- **Subject** and **Body**.
- **HTML body** (optional): an HTML file whose content goes as the email's
  HTML body, with **Body** as the plain-text version for clients that don't
  show HTML. `{steps.1.html}` is the HTML export of a **Run a notebook**
  step 1. Up to 10 MB; a missing file fails the step.
- **Attachments**: file paths. With variables, `{steps.1.file}` attaches the
  file that step 1 produced (the schema comparison, an export, a backup, the
  documentation, a notebook's export or copy). If an attachment does not exist or is not a file, the step
  fails. **Attachments can add up to 20 MB.**
- **Only if…**: see [above](#only-if). With **A previous step failed**, the
  step that fails must continue with the next one.

All the fields accept [variables](#variables). The step fails, with the
reason in the history, if there is no server configured, if an address is not
valid or if the server rejects the email.

**The history does not store the text of the email**: only the recipients and
the names of the attachments. It produces `recipients` (the number of
recipients, including CC).

An email does not change the database, so the step does not ask for approval.
Be careful with what you attach: the file leaves this machine.

### Send a message

Posts a short text to a chat the user already has:

| Channel | What it needs | Where it comes from |
|---|---|---|
| **Microsoft Teams** | The channel's webhook URL | In the channel: **Workflows › Post to a channel when a webhook request is received**. It must be on Microsoft's domains (`logic.azure.com`, `api.powerplatform.com` or `webhook.office.com`). |
| **Slack** | The Incoming Webhook URL | A Slack app with **Incoming Webhooks** on, with a webhook for the channel (`https://hooks.slack.com/…`). |
| **Telegram** | The bot token and the chat | A bot made with @BotFather; the chat is the group's or channel's number (with the bot as a member) or a public channel's `@name`. |
| **ntfy** | The topic URL and, if the topic is protected, an access token | A topic on `ntfy.sh` or on a server of the user's own, public and over HTTPS. |

- **Text**: accepts the [variables](#variables). The default,
  `{results}`, says what each earlier step did; `{alerts}` adds their
  alerts. The title is **DBine · task name**. Texts longer than **3,500
  characters** are cut.
- **Only if…**: the same options as **Send an email** (see
  [above](#only-if)).
- **Test**: sends a test message now, with the step as it is in the editor,
  and shows **OK** or the service's error.

**Secrets.** The webhook URL, the bot token and the ntfy token are secrets.
When the task is saved they go to the vault under
`task-secret:<task>:<step>`, together with the channel they were typed for;
the task keeps the fields empty (an empty field means "unchanged"). A saved
secret is used **only for that channel**: switching a step from Slack to ntfy
never sends the Slack webhook to ntfy. Removing the step or the task deletes
them. They are never in the task's definition, the history, the logs, cloud
sync, exports, telemetry or the MCP server, and errors never show them: every
URL in an error is cut to its host and the tokens are replaced with `•••`.

**Network.** The message goes only over **HTTPS**, to the channel's own hosts
(Microsoft's for Teams, `hooks.slack.com`, `api.telegram.org`, the ntfy
server of the URL). DBine resolves the name itself and refuses a server that
is this computer, the local network, link-local (the clouds' metadata service
`169.254.169.254`), CGNAT or reserved, before and after resolving it; the
connection is pinned to the addresses checked, goes without a proxy, follows
**no redirects** and waits at most **20 seconds**. That is why a self-hosted
ntfy on the local network, or over plain `http://`, is not accepted: the
server has to be public.

**The text is data.** Each variable's value is escaped for the channel, so
what a step produced can't add links or mentions: in Slack `<`, `>` and `&`
are escaped (`<!channel>`, `<@U…>` and `<url|text>` stay text) and in Slack and
Teams an `@` can't start a mention; in Teams a Markdown link `[text](url)` is
broken. Telegram gets plain text (no parse mode) and ntfy plain text (no
Markdown). What the user typed in the text itself is sent as written.

**The history does not store the text of the message**, only where it went
("Message sent to Slack"). The step produces nothing for later steps.

A message does not change the database, so on its own the step does not ask
for approval. In a task that **does** ask for it (see
[Changes are approved](#changes-are-approved)), where its messages go is part
of what is approved.

## Variables

In file names, folders, scripts, emails and messages you can use:

| Variable | Value |
|---|---|
| `{task}` | the task name |
| `{date}` | `YYYY-MM-DD` |
| `{time}` | `HHMMSS` |
| `{datetime}` | `YYYY-MM-DD_HHMMSS` |
| `{year}`, `{month}`, `{day}` | the parts of the date |
| `{steps.N.key}` | what step number `N` produced |
| `{results}` | one line per step that ran before this one: ✓ fine, ✗ failed or – not run (its **Only if…**), its number, name and summary |
| `{alerts}` | the alerts the earlier steps raised, one per line |

`{results}`, `{alerts}` and an AI agent's `{steps.N.answer}` work only in the
text of a mail or a message (subject and body): they carry text that comes
from the databases, such as an earlier step's error or what the agent read,
so a script's SQL, a file name or folder, an address, an attachment path or
another agent's prompt leaves them as written. They're written in DBine's interface language (the one
picked in **Settings › General › Language**, or the system's), also when the
task runs with DBine closed. Errors that come from a database server stay in
the server's own words.

The default name of a file is `{task}-{datetime}`. The characters that some
system does not accept in a name (`/ \ : * ? " < > |`) are replaced with `_`.

What each step produces:

| Step | Keys |
|---|---|
| Run a script | `statements`, `affected`, `errors` |
| Export to file | `file`, `rows` |
| Compare schemas | `differences`, `file` |
| DBine copy | `file`, `rows` |
| Document the database | `file`, `tables` |
| Run a notebook | `file`, `html`, `markdown`, `notebook`, `cells` |
| AI agent | `file`, `answer`, `calls`, `refused` |
| Send an email | `recipients` |

Example: a step 1 that exports and a step 2 that saves a copy as
`copy-{steps.1.rows}` generates `copy-1204.sql` if step 1 exported 1204 rows.
A variable that does not exist is left as is, not replaced.

## Notify

- **If it fails or finds differences** (default): notifies when the run did
  not finish **OK**, or when a step raised a warning (the comparison that
  found differences).
- **Always.**
- **Never.**

It is a system notification, because with DBine closed there is no window to
show it in: Notification Center on macOS, a toast on Windows and
`notify-send` on Linux. If the system cannot show it, it stays in the log and
nothing more.

## Changes are approved

A task with **Run a script** steps, or notebook cells, that **change data or
structure** runs on its own, with nobody watching. That is why it has to be
approved.

- When saving, DBine shows **This task changes data or structure**, with each
  step (and, for a notebook, each cell), its connection › database and the
  first statement it writes (`DELETE`, `ALTER`…). **Approve and save**
  leaves it ready.
- In engines that do not use SQL, a read cannot be told apart from a write:
  **any script counts** as a change.
- Connections tagged `prod`, `production`, `producción` or `prd` are marked
  as **PROD**.
- If the connection, the database or the script of one of those steps (or
  the notebook file or the text of one of those cells) is edited afterwards, the task **does not run them** until it is approved
  again. The list shows **There are unapproved changes** and the run fails
  saying that the task must be opened and saved again. Changing the time, the
  name or the other steps does not require approving again.
- In such a task, where each **Send a message** step sends is also approved:
  the channel and the host (for Telegram, the bot's number and the chat),
  never the secret part of the URL or the token. Pointing a message at
  another host asks for the approval again; a new webhook on the same host
  does not.
- A **read-only** connection stays read-only in the task and needs no
  approval.
- Exporting, comparing, making backups, documenting the database and sending
  emails or messages do not ask for approval: they do not change the database (the
  comparison writes a script to a file, it does not run it).
- An **AI agent** step isn't part of this approval: its SQL isn't known before
  it runs. The AI approval setting decides for it (see [AI agent](#ai-agent)).

## How it runs with DBine closed

When saving, DBine registers the task in the system scheduler. At the given
time, the system starts DBine in a **windowless mode**: it loads the task,
runs it and exits. In that mode nothing else of the app starts (no MCP
server, no updater, no telemetry, no cloud sync). A task with an
[AI agent](#ai-agent) step also loads the AI providers (with their API keys,
read from the vault with the same 45-second limit as passwords) and the MCP
activity log, without starting the MCP server; the built-in model's engine is
downloaded on first use as in the app. Whatever needs the user's approval is
asked of DBine when it's open, and refused at once when it's closed (see
[AI agent](#ai-agent)).

This mode runs every scheduled run, also when DBine is open: only **Run now**
and the phone app run the task inside the app.

The system entry carries **only the task id**, never connections or
passwords.

| System | What is registered | Conditions |
|---|---|---|
| macOS | A LaunchAgent in `~/Library/LaunchAgents` | Runs while the user is signed in. DBine has to be in **Applications**: it refuses to schedule from the disk image or from a temporary copy that macOS made. |
| Windows | Task Scheduler, under the `DBine` folder | "Only when the user is logged on". If the computer was off, it runs when it is turned on. |
| Linux | A systemd user timer; if there is no systemd, a `crontab` line | With cron, the keychain may not be accessible: a task that needs saved passwords may fail. |

- On startup, the app **registers again** the active tasks. That covers DBine
  having been moved to another folder or updated.
- On macOS, entries registered under the old identifier's label
  (`com.addlayer.dbine.task.<id>`) move to `io.addlayer.dbine.task.<id>` on
  that same startup, once the state was copied: the new one is registered
  before the old one is removed, so a task never runs twice. From then on
  tasks run from the newest app ([identifier-migration.md](identifier-migration.md)).
- If the system rejects the task, it is saved anyway and the list says **Not
  scheduled in the system**, with the reason.
- In a development build, tasks are not registered.

### Passwords

Tasks use the connections' **saved passwords**. A connection that does not
save its password **cannot run unattended**.

On macOS, after an update the system may ask for keychain access again. As
there is nobody to answer, the run fails after 45 seconds with a message that
asks you to open DBine once and choose **Always Allow**. This will stop
happening once versions are signed with a stable Developer ID.

## Run now

**Run now** runs the task inside the app, in the background, and records it in
the history just like a scheduled run. With unsaved changes in the tab, the
button is disabled (**Save your changes before running it**).

## History

Each task keeps its **last 200 runs**. For each one you can see:

- the state (**Running**, **OK**, **With errors**, **Failed**);
- whether it was **scheduled** or **manual**;
- the summary of each step, for example how many rows were exported and to
  which file;
- the server messages (`PRINT`, warnings) and the errors.

**Results, data rows and passwords are not stored.**

## Estimated duration

The task list and the task's tab show the **estimated duration**: the median
of its last 20 successful runs, from the history above. A running task shows
the time it has been running against it (`elapsed / estimate`, and "más de lo
estimado" once past it). A task with no successful run has no estimate.

## Settings › Mail

The server used by the **Send an email** steps. It is in **Settings › Mail**
and is stored **only on this machine**: tasks run here, so it is not synced.

- **SMTP server** and **Port** (587 by default).
- **Security:** **STARTTLS (port 587)**, **SSL/TLS (port 465)** or
  **Unencrypted**. Unencrypted, the user, the password and the emails travel
  readable over the network: use it only with a server on your local network.
- **User** and **Password**: empty if the server does not require signing in.
  **The password is stored in the system keychain**, never in the state file
  or the logs. If you leave it empty, the stored one is kept (**Saved**);
  without a user, none is stored.
- **Sender address** (required) and **Sender name**.
- **Send a test email:** sends an email to the recipient you type, with what
  is in the form (saved or not). If it fails, it says what: connection
  refused or not answering, secure connection failure (the security does not
  match the port), user or password rejected, or the server's rejection.

Each SMTP command waits up to 30 seconds and the whole send, 120.

## Only on this machine

Tasks point to this machine's connections and folders. **They are not part of
the backup or of cloud sync**, and restoring a backup does not delete them.
The same goes for the mail server and its password.

What each engine supports is in
[`engine-support.md`](engine-support.md#scheduled-tasks).

## Contract

Tasks add no methods to the drivers: each step type uses what already exists.

- **Run a script:** the query's script runner.
- **Export:** `Session::execute` with the result exporter, in a read-only
  session.
- **Compare schemas:** the schema loading and `Driver::sync_script`.
- **Engine backup:** `Driver::backup()` and `Driver::backup_script()`.
  **DBine copy:** `list_objects` and script generation.
- **Document the database:** the same as the feature
  ([`database-docs.md`](database-docs.md)), in a read-only session.
- **Run a notebook:** the notebook's own paths, run without a window
  (`src-tauri/src/notebook/headless.rs`): connection cells through the
  scheduled scripts' runner on a session per connection and database
  (a read-only one for the cells outside the approved writes),
  DataFrame SQL cells through `notebook::local::run_local` (the function
  behind the app's `notebook_run_local`), the export through
  `notebook::export`. What the tab does in TypeScript (resolving targets,
  turning a run into a cell's result) is done again there, the same way.
  Command: `scheduled_notebook_plan` (what the step's editor shows; it runs
  nothing). Notebook parameters come in through `executable_cells`
  (`notebook::params::prepare_notebook`); write cells through `write_cell`
  (what the editor shows and authorizes) and `write_unattended`
  (`notebook::write`'s prepare and run).
- **Send an email:** it does not use the driver; it sends over SMTP with the
  server from **Settings › Mail**. Commands: `mail_settings_get`,
  `mail_settings_save` and `mail_test`.
- **Send a message:** it does not use the driver; it posts to the chat
  service over HTTPS (`src-tauri/src/tasks/message.rs`). Command:
  `scheduled_message_test` (the **Test** button).
- **AI agent:** the MCP server's tools (`mcp::tools::task_call`, scoped to the
  step's connections and databases) and the assistant's tool loop
  (`commands/ai_loop.rs`), in `src-tauri/src/tasks/agent.rs`. Its config
  (`ai_agent`): `provider`, `model`, `prompt`, `connections`
  (`[{connection_id, databases}]`), `allow_data`, `allow_writes`,
  `max_calls`, `max_minutes`, `approval_minutes`, `folder`, `file_name`.

The model (`ScheduledTask`, `Step`, `TaskRun`) is in
`crates/dbine-core/src/tasks.rs`. Each step type is a function in
`src-tauri/src/tasks/steps.rs` that receives its configuration as JSON, so a
new type changes neither the model nor the tables.
