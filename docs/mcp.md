# MCP server

DBine can act as a local MCP (Model Context Protocol) server. With it,
assistants such as Claude Code or Codex can see your connections, browse the
structure of the databases and, where you enable it, run read-only queries
or, approving each one, changes. It only works while DBine is open.

## How to turn it on

1. Open **Settings › MCP** and turn on **MCP server**. It comes off.
2. Check the **port** (`27517` by default). If another program is using it,
   DBine warns you right there: pick another one and save it. DBine doesn't
   change the port on its own.
3. Under **How to connect it**, pick the assistant and press **Install**
   (see [Install in one click](#install-in-one-click)), or create a client
   per assistant under **Clients** ("Claude Code", "Codex"…) and paste its
   configuration yourself. DBine shows a client's token **only once**,
   together with the configuration ready to paste.

## Install in one click

For Claude Code, Claude Desktop, Cursor and Codex, Settings › MCP › How to
connect it shows whether DBine is set up in that assistant, and offers
**Install**, **Update** or **Remove**:

| State | What it means |
|---|---|
| Not detected | The assistant's folder isn't on this computer. You can still install. |
| Not installed | Its configuration has no `dbine` entry. |
| Installed | The entry has DBine's current address and the token of one of its clients (it says which). |
| Outdated | The entry has another port, a revoked token or another shape: **Update** rewrites it. |
| Can't be read | The file isn't valid JSON or TOML. DBine doesn't touch it: copy and paste the snippet instead. |

Before writing, DBine shows the file and exactly what goes in it (with the
token cut). It writes the same entry as the snippets below, in each
assistant's own file:

| Assistant | Where |
|---|---|
| Claude Code | `~/.claude.json` (`mcpServers`), the file `claude mcp add --scope user` writes. DBine edits the file itself: the command would put the token in the process arguments, which other users of the machine can read. |
| Claude Desktop | `claude_desktop_config.json` in `~/Library/Application Support/Claude` (macOS), `%APPDATA%\Claude` (Windows) or `~/.config/Claude` (Linux), through `mcp-remote`. |
| Cursor | `~/.cursor/mcp.json` |
| Codex | `~/.codex/config.toml` (or `$CODEX_HOME/config.toml`), `[mcp_servers.dbine]` |

- Only the `dbine` entry changes: other servers and settings stay, and so do
  a TOML file's comments and layout and a JSON file's key order and
  indentation. The previous file is kept next to it with `.bak` at the end of
  its name.
- The file is readable by your user only, since it holds the token.
- The token: in the dialog of a client just created, that client's. From the
  page, the one the entry already has while it's still valid (a new port
  keeps it); otherwise DBine creates a client named after the assistant
  ("Cursor", "Cursor (2)"…), which then appears under **Clients**.
- **Remove** takes out the `dbine` entry only. The client and its token stay
  until you revoke them.
- Restart the assistant afterwards so it reads the new configuration.

## Access levels

Each connection has a level, which decides what a client can do with it:

| Level | What it allows |
|---|---|
| Disabled | Nothing: clients don't see the connection. |
| Schema | List databases and objects, and see columns, keys, indexes and foreign keys. No data. |
| Read | Also: sample rows (up to 100), read-only queries (up to 500 rows, 30 s by default) and estimated execution plans. |
| Write | Also: changes to data and structure with `execute`. Each one is approved in DBine before it runs, unless approvals are turned off (see [Approvals](#approvals)). |

The **default level** is chosen in Settings › MCP and applies to connections
without their own level. Out of the box it's **Schema**. In each connection's
form, **MCP access** lets you use the default or set another one.

Two caps always apply, whatever level is chosen (and whatever the approval
setting says):

- a connection tagged as production (`prod`, `production`, `prd`, `produccion`
  or `producción`, any case) never goes beyond **Read**;
- a connection configured as read-only never goes beyond **Read**.

## Tools

| Tool | Level | What it does |
|---|---|---|
| `list_connections` | Schema | Name, engine and level of each visible connection. Never shows hosts, users or passwords. |
| `list_databases` | Schema | A connection's databases. |
| `list_objects` | Schema | Tables, views, collections and other objects of a database. |
| `describe_object` | Schema | Columns, primary key, foreign keys and indexes. |
| `index_usage` | Schema | A table's indexes and how much they're used: reads, writes, percentage of reads, unused and disabled. |
| `sample_rows` | Read | The first rows of a table or collection. |
| `run_query` | Read | A read-only query in the engine's language. Runs at once where the server enforces the read; elsewhere it waits for the user's approval (see [Reads](#reads)). |
| `explain` | Read | A query's estimated plan, in the engines that have plans. Same rule as `run_query`. |
| `execute` | Write | Code that changes data or structure, in the engine's language. Waits for the user's approval. |

### Result format

`sample_rows`, `run_query` and `execute` return their rows in one of two
formats. **Settings › MCP › Result format** picks the one clients get when
they don't ask; each call can ask for the other with its `format` argument
(`"text"` or `"toon"`).

- **Text (table)**, the default: a line of column names and one line per row,
  with the cells separated by ` | ` and `NULL` for nulls.
- **TOON (compact)**: [Token-Oriented Object Notation](https://github.com/toon-format/spec)
  (spec 4.4), which takes fewer of the model's tokens. Each result is a
  tabular array: the columns once in the header, then one row per line with
  the values separated by commas. A string is quoted when it could be read
  as something else (a comma, colon, quote, bracket or brace inside it,
  spaces at either end, empty, or looking like a number, `true`, `false` or
  `null`), with `\\`, `\"`, `\n`, `\r` and `\t` escapes; nulls are `null`. A
  result with nested values (documents, arrays) uses TOON's list form
  instead, a repeated column name gets `_2`, `_3`…, and a result without
  rows gives its `columns` and `rows: []`.

```
rows[2]{id,name,note}:
  1,Ana,null
  2,"Beto, Jr.","x: y"
(2 rows)
```

Both formats have the same limits: the same row caps, cells cut at 300
characters, the answer cut at 200,000 characters, and the same row-count
line at the end (`(2 rows)`, or `(100 of 2300 rows shown; limit 100)`).
DBine's own assistant and scheduled tasks get the text table unless a call
asks for TOON.

## Reads

DBine's own check of the query text (below) is defense in depth, not the
security boundary. What lets `run_query` and `explain` run without asking is
the database server itself, and only for statements that call nothing but
built-in, side-effect-free functions:

- **Server-enforced read.** Where the engine supports it, and the query
  passes the function check below, `run_query` runs
  the query as **one statement** (the protocol refuses a second one) inside a
  **read-only transaction** the statement can't leave, rolled back
  afterwards (`Session::run_read_only`). The server refuses any write. A
  query with several statements is rejected: send one per call. `explain` on
  these engines gives the estimated plan on the read-only session (nothing
  runs).
- **Function check.** Some functions act outside the transaction, and its
  rollback doesn't undo them: pausing WAL replay, starting a backup,
  resetting statistics, advisory locks, signalling other sessions, `dblink`,
  a user's function written in an untrusted language. Others run SQL handed
  to them as text (`ts_stat`, `query_to_xml`, `crosstab`…). So the
  approval-free path uses an **allowlist**, never a list of what to block:
  DBine reads the statement's tokens with the engine's dialect and finds
  every function call, in subqueries too. If any of them isn't a built-in
  of that engine on the list (aggregates, window functions, string, math,
  date, conversion, JSON and array functions, and the catalog readers
  metadata queries use, such as `pg_get_viewdef` or `pg_size_pretty`), the
  query asks for approval as below. That covers user-defined functions,
  schema-qualified names (except PostgreSQL built-ins under `pg_catalog`),
  quoted names, functions that sleep, lock, touch sequences, settings or
  files, and every function that runs SQL text. Statements in a language
  other than SQL always ask (Qdrant's, Chroma's, Pinecone's and Milvus's requests
  too: whether a request only reads depends on the connection's API key or user,
  which DBine can't check; Chroma's own server checks no key at all; Ahnlich's
  and Ahnlich AI's too: they have no read-only mode to ask the server for),
  except Neo4j's Cypher, Weaviate's `SEARCH` and GraphQL and HelixDB's native
  read batches. For Cypher the list is
  Neo4j's own functions (Cypher 25's `vector_distance`, `vector_norm`,
  `vector_dimension_count` and `vector()` among them, and
  `vector.similarity.*`) and its vector and full-text index searches
  (`db.index.vector.queryNodes`…); a plugin's function or procedure (APOC,
  GDS), any other procedure, `LOAD CSV` or a name in backticks asks. A
  Cypher write isn't asked about: the enforced read refuses it. Weaviate's
  search API is gRPC (its GraphQL is deprecated, and new Weaviate Cloud
  clusters come without it): a `SEARCH` is its `SearchRequest` as JSON, and
  the driver sends it to the `Search` call and nowhere else, which has no
  way to write. It runs without asking only when the text is exactly one
  `SEARCH` (the keyword and one JSON object, with no comment lines or other
  units around it) and every field of the request, by its `.proto` name or
  its JSON name and each once, is on the list of those that read stored
  data: `collection`, `tenant`, `consistency_level`, `properties`,
  `metadata`, `group_by`, `limit`, `offset`, `autocut`, `after`, `sort_by`,
  `filters`, `bm25_search`, `near_vector`, `near_object` and the API flags
  (`uses_123_api`, `uses_125_api`, `uses_127_api`); the messages under those
  hold no model call. `hybrid_search`, `near_text`, `near_image`,
  `near_audio`, `near_video`, `near_depth`, `near_thermal`, `near_imu`,
  `generative` and `rerank` make Weaviate call a model module and ask, and so
  do `boost` (not reviewed), any other name and `AGGREGATE`; the driver
  checks the fields again on the message it sends. The list is pinned to the
  `SearchRequest` of the server's version by a live test. Weaviate's
  GraphQL has no mutations, so a query sent to its GraphQL endpoint can't
  write, but some arguments and fields make
  Weaviate call a model module, which bills your AI provider account
  (`nearText`, `nearImage` and the other `near…` searches of a module,
  `ask`, `hybrid`, whose query is vectorized, and `_additional` fields such
  as `generate`, `rerank` or `summary`). So a GraphQL query runs without
  asking only when the text is exactly one query (`Get`, `Aggregate` or
  `Explore`, with no comment lines, REST requests or other queries around
  it), with no variables, directives or named fragments, and every
  argument, key of an argument's object and `_additional` field it uses is
  on the list of those that only read stored data: `where`, `limit`,
  `offset`, `after`, `sort`, `nearVector`, `nearObject`, `bm25`, `groupBy`,
  `group`, `autocut`, `objectLimit`, `tenant` and `consistencyLevel`; and
  `id`, `vector`, `vectors`, `distance`, `certainty`, `score`,
  `explainScore`, `creationTimeUnix`, `lastUpdateTimeUnix`, `isConsistent`
  and `group` in `_additional`. Any other name asks, and so do REST
  requests (whether one only reads depends on the connection's API key).
  HelixDB's native queries (the JSON operation tree sent to `POST /v2/query`)
  are server-enforced: a batch marked `request_type: "read"` is refused by
  the server if it holds any mutation, including `create_index`. It runs
  without asking only when the text is exactly one batch, written as a JSON
  object alone or as `POST /v2/query` with the body on the next line, with
  `request_type: "read"`, a `query` that has only `read`, and no key
  repeated in any object. The driver rebuilds the batch before sending it
  (`request_type: "read"` first, only the read batch, each key once), so
  what the server runs is what was checked. These ask for approval: Cypher
  and SQL (`/v2/cypher` and `/v2/sql` are translated, and a read can't be
  told from a write by the text alone), `GET` requests, explains, a path with
  parameters (a query string: DBine doesn't know what they change),
  comments, a second unit or extra text, writes, and a `read` batch mixed
  with `write`. This was checked against server v0.0.19.
  The check sees calls, not what an object runs
  inside: a view, a user-defined cast or operator, or a user's function
  that shadows a built-in's name can still call code, which the read-only
  transaction contains but can't undo if it acts outside it.
- **Approved read.** Where the engine can't enforce it (and with a driver
  downloaded before this version, which doesn't know the call), or the query
  calls a function outside the allowlist, DBine asks
  you first, with the same dialog as writes (see [Approvals](#approvals)),
  marked as a **read**. Only after you approve it does the query run, in the
  read-only session described below. This also applies to `explain`: SQL
  Server's estimated plan, for instance, runs the batch under `SHOWPLAN`, so
  the text check alone isn't a boundary.
- `sample_rows` doesn't ask: DBine writes its query itself (the engine's
  browse query for the quoted object name), the model doesn't.

Which engines enforce reads on the server: [engine-support.md](engine-support.md#server-enforced-reads-mcp-and-the-ai-assistant).

Queries always run in the MCP server's own read-only session. In SQL engines,
a statement that modifies data or structure is rejected before reaching the
server, in both paths. Every word of the statement is checked, not only the
first one, so these are rejected too:

- a write hidden after a read in a T-SQL batch;
- a data-modifying CTE;
- `SELECT … INTO`;
- `EXEC`;
- `SET`;
- functions with side effects (`set_config`, `dblink_exec`, `xp_cmdshell`…).

Where the engine has a server-side read-only mode (PostgreSQL, MySQL), the
session also runs in it, and the statements that would switch it off are
rejected. The other engines use their own read-only mode. That also applies to
connections with the **Write** level: to change anything, the assistant has to
use `execute`.

## Similarity searches

A similarity search over vectors runs without approval where the server
enforces the read and every function it calls is a side-effect-free built-in;
the tools also describe each vector index (algorithm, distance, parameters).
In LanceDB, DBine plans the read itself with DataFusion, with DDL, DML and
statements disallowed, so no write can run. A read runs without approval when
it calls only DataFusion's built-ins and LanceDB's own distances and `fts`.
In Faiss every read needs approval, like a write.
Details: [vectors.md](vectors.md#ai-assistant-and-mcp).

## Approvals

Every time an assistant asks for `execute`, or for `run_query` / `explain`
on an engine that can't enforce reads on the server, DBine opens a window
(even if minimized or hidden) with the client, the connection, the database,
whether it is a **read** or a **write**, and the exact code, and doesn't run
anything until you answer:

- **Approve**: only that request runs, in the MCP server's own session and
  with the same time limit as queries (30 s by default). The assistant
  receives "approved and executed" with the affected rows or the ones it
  returned.
- **Reject**: it doesn't run; the assistant receives "rejected by the user".
- **Approve all**: this request and the following ones of the same kind
  from that client run without asking, until you close DBine, remove it or
  revoke the client. The risk is yours. Reads and writes are kept apart:
  approving every read doesn't approve any write, and the other way round.
  While active, Settings › MCP shows it next to the client ("Approving
  everything until DBine is closed" for writes, "Approving all reads until
  DBine is closed" for reads), each with its **Remove** button.

If you don't answer within **2 minutes**, the request is rejected and the
assistant receives "no response: rejected". If several arrive at once, they're
shown one at a time, with the number still waiting. Each request and its
result (approved, rejected or no response) are recorded in the activity.

The same dialog shows the requests of a scheduled task's
[AI agent step](scheduled-tasks.md#ai-agent), worded as the task's ("The task
“Cierre” wants to modify…"): from a run in DBine, and from a run the system
scheduler started while DBine is open, which asks through the state file. It
waits as long as the step says (10 minutes by default), and its **Approve
all** covers the rest of that run only. When the step lists the databases it
may use, code that names another one is refused before the dialog, and code
DBine can't place within them asks even with the approval setting off
([scheduled-tasks.md](scheduled-tasks.md#ai-agent), "Databases the agent may
use").

### The approval setting and "Approve all"

Whether these requests are asked at all is decided by **Settings › AI ›
"Ask for approval before the AI changes data or structure"**
([ai-assistant.md](ai-assistant.md#approvals)), which applies to every AI:
MCP clients, DBine's assistant and the agent step.

- **On (the default):** each request waits for the dialog above. **Approve
  all** stays as the per-client option for this session of DBine.
- **Off:** no dialog: `execute` (at the `write` level) and unenforced reads
  run at once, and the client receives "run without asking for approval (the
  user turned it off in DBine)". They're logged as such in the activity. The
  access levels and the production and read-only caps still apply, and so does an
  agent step's list of databases.
- A company (DBine Enterprise) can lock the setting on.

## Connect Claude Code

With `--scope user` it's available in all projects, not just the folder where
the command is run.

```sh
claude mcp add --scope user --transport http dbine http://127.0.0.1:27517/mcp --header "Authorization: Bearer <token>"
```

## Connect Codex

In `~/.codex/config.toml`:

```toml
[mcp_servers.dbine]
url = "http://127.0.0.1:27517/mcp"
http_headers = { "Authorization" = "Bearer <token>" }
```

## Cursor

In `~/.cursor/mcp.json` (or `.cursor/mcp.json` inside a project):

```json
{
  "mcpServers": {
    "dbine": {
      "url": "http://127.0.0.1:27517/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

## Claude Desktop

Claude Desktop only starts local servers by command, so it uses `mcp-remote`
as a bridge (it needs Node). In
`~/Library/Application Support/Claude/claude_desktop_config.json` (on Windows,
`%APPDATA%\Claude\claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "dbine": {
      "command": "npx",
      "args": ["-y", "mcp-remote", "http://127.0.0.1:27517/mcp", "--header", "Authorization:${DBINE_AUTH}"],
      "env": { "DBINE_AUTH": "Bearer <token>" }
    }
  }
}
```

Then restart Claude Desktop.

## VS Code (Copilot)

```sh
code --add-mcp '{"name":"dbine","type":"http","url":"http://127.0.0.1:27517/mcp","headers":{"Authorization":"Bearer <token>"}}'
```

## Windsurf

In `~/.codeium/windsurf/mcp_config.json`:

```json
{
  "mcpServers": {
    "dbine": {
      "serverUrl": "http://127.0.0.1:27517/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

## ChatGPT

It can't be connected. ChatGPT calls MCP servers from OpenAI's servers, so it
needs a public HTTPS URL, and DBine's listens only on this machine
(`127.0.0.1`) on purpose. Exposing it to the internet through a tunnel would
leave the databases within reach of anyone who has the URL and the token: we
don't recommend it. To use an OpenAI model with DBine, use Codex (above).

## Other clients

Those that accept an `mcpServers` block with HTTP servers:

```json
{
  "mcpServers": {
    "dbine": {
      "type": "http",
      "url": "http://127.0.0.1:27517/mcp",
      "headers": { "Authorization": "Bearer <token>" }
    }
  }
}
```

In every case, `<token>` is the one DBine shows once when the client is
created, and the port is the one listed in Settings → MCP server.

## Activity

Every call is recorded on this machine with the time, the client, the
connection, the database, the tool, a summary (the query, trimmed), the
whole query or code of `run_query`, `explain` and `execute` (up to 64 KB),
and the result with the number of rows, or the engine's error. Never the rows
themselves. When DBine's assistant or an agent step uses a remote model that
may not receive data, the model only learns whether a call worked: the
engine's error and what a change did stay here (and, in the chat, under the
call). The last
10,000 are kept and shown in Settings › MCP, filterable by client or by
connection.

The tool says how a read or a write was allowed: `run_query · read enforced
by the server`, `run_query · approved`, `run_query · approved (approve all)`,
`run_query · approved in the chat` (DBine's assistant), `execute · without
asking for approval (turned off)`, and the request, rejection or lack of
response of the ones that asked. An agent step's call refused because the task
ran with DBine closed says `rejected: DBine was closed`, and a write sent to
`run_query` or `explain`, refused before it reaches the server, says
`run_query · refused: the query writes and this tool only reads`.

Besides MCP clients, the log has DBine's own AIs: "DBine assistant" (the chat)
and each scheduled task's agent step, as "Task “name”".

## Sessions

MCP has no sessions of its own: each call arrives separately. DBine groups a
client's calls with no pause longer than 30 minutes into a session: what an
agent did. Each run of a scheduled task's agent step starts a session of its
own, however soon after the last one. Settings › MCP lists them, newest first, with the same filters as
the activity: the client, when, the connections it used and what it did (calls,
reads, writes, rejected and failed ones).

**Open as notebook** turns a session into an untitled notebook to continue the
work from:

- A first text cell with the client, the time and the counts.
- What it only looked at (connections, databases, objects, their structure,
  sample rows) in one text cell, as a list, without repeats.
- Each query it read with (`run_query`, `explain`) as a SQL cell on the
  connection and database it used, in order. Only the ones that ran: a query
  that was rejected, refused because it writes, or failed is text with its code
  (after the error, when it failed), so "Run all" doesn't run it. No results
  come from the agent: you run the cells.
- Each write as text with its code, approved or not ("the agent ran this
  write, approved at 14:32"): never a SQL cell, so "Run all" doesn't run it
  again.
- New cells go to the connection and database of its first query that ran.

The notebook is like any other: it can be edited, run, charted and saved.
Calls recorded before DBine kept whole queries show their summary instead.

## Security

- **Local only.** The server listens on `127.0.0.1`, never on the network. It
  rejects requests coming from a browser page (`Origin` header) and those
  arriving with a different host name.
- **Token per client.** Every request carries `Authorization: Bearer <token>`.
  Each client is revoked separately and stops working immediately.
- **Fingerprint only.** DBine stores the token's SHA-256, never the token. If
  you lose it, revoke the client and create another.
- **Caps.** Production connections (a production tag) and read-only ones never
  go beyond Read, and every write needs your approval in DBine.
- **Reads.** A query from the assistant runs without asking only inside a
  read-only transaction the server enforces; on other engines you approve it
  first. DBine's text check is an extra layer, not the boundary.
- **No credentials.** No response or the activity log includes passwords,
  tokens or other secrets, and `list_connections` doesn't show hosts or users.
- **Query results reach the model.** What `sample_rows` and `run_query`
  return is sent to the assistant and, depending on how it works, to the
  model's provider. Enable **Read** only where that's acceptable.
- All of this is local to this machine: the server configuration, the clients
  and the activity don't travel in the cloud backup. Each connection's level
  does, with the rest of the connection.
