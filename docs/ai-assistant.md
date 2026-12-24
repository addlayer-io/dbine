# AI assistant

A chat in the right sidebar. It opens with the sparkles icon in the activity
bar or with ⌘I. It is useful for:

- writing queries;
- explaining or fixing the query in the editor;
- understanding the database structure.

## Main rule: changes only with your approval

By default the assistant **changes nothing without your approval**. What
modifies data or structure it writes as code for you to run, or, when you
ask it to make the change, it asks to run that exact code and waits for
your yes ([Approvals](#approvals)).

- **Reads:** with a local model it can read the tab's connection (see "Query
  the whole connection") through the read tools of the MCP server, which
  open read-only sessions and reject any write. Claude Code, Codex and the
  API-key providers get only the catalog tools (metadata, never rows).
- **Changes:** on the tab's connection it can also run `execute`, the MCP
  server's write tool, when you ask it to make a change ("delete the test
  rows", "add the column"). The chat shows a card with the model, the
  connection › database and the exact code, with **Approve** and **Reject**;
  "Approve reads in this conversation" never covers a change. If you reject
  it, nothing runs and the model is told so. Never on a read-only connection
  or one with a production tag: there the assistant only reads.
- **What it gets back from a change:** a local model gets the rows affected
  and the rows a statement returns (up to 100), or the engine's error. A
  remote model only learns whether the change worked: not how many rows it
  changed, not what it returned and not the engine's error, since an error
  can quote the rows it was about. Those show under the call in the chat
  (the list of tools it used) and in the MCP activity, for you only.
- **Logged:** every change, approved, rejected or run without asking, is in
  the MCP activity as "DBine assistant" (Settings › MCP › Activity).
- If you ask it "write the query to drop table X", it writes the
  `DROP TABLE` and nothing else: it runs a change only when you ask for the
  change itself.
- Each code block has three actions:
  - **Add to query**: the main action. It appends the code to the end of the
    open query and leaves it selected. If there is no open query, it opens a
    new one on the active tab's database.
  - **Replace**: swaps the editor content for the code, for example when it
    was asked to fix the query. ⌘Z undoes it.
  - **Copy**.
- Any block that modifies data or structure (`DROP`, `DELETE`, `UPDATE`,
  `ALTER`, `TRUNCATE`, `INSERT`… and their equivalents in Mongo or Redis)
  shows a fixed UI warning: "Changes data or structure. Nothing was run:
  review it before you run it yourself." The warning does not depend on what
  the model says.
- The prompt also tells it that it does not run anything nor claim to have
  run anything, with an example at the end, which is what small models
  respect best. Where it may change the connection, a last part (in English,
  like every new prompt) describes `execute`: only when the user asks for the
  change, and never say something changed unless DBine's result says so.

## Approvals

One setting decides whether the AI waits for you: **Settings › AI › "Ask for
approval before the AI changes data or structure"**.

- **What it covers:** every AI that reaches your databases through DBine:
  this assistant, [MCP clients](mcp.md#approvals) and the scheduled tasks'
  [AI agent step](scheduled-tasks.md#ai-agent). It covers changes
  (`execute`) and the reads the server can't enforce as read-only
  ([engine-support.md](engine-support.md#server-enforced-reads-mcp-and-the-ai-assistant)).
- **On (the default):** each such call waits for your approval: the chat's
  card, or DBine's approval dialog for MCP clients and agent steps.
- **Off:** turning it off asks first, with what it means. Then those calls
  run without asking, and they're still logged in the MCP activity, marked
  "without asking for approval": they go through the same tools, never
  another path. It's your decision: DBine doesn't second-guess it.
- **What stays, on or off:** a read-only connection and a production tag cap
  the AI at reading; MCP's per-connection level still applies to MCP
  clients; remote models still get no rows unless you opt in (the chat never
  sends them; an agent step only with its own opt-in).
- **Company lock:** DBine Enterprise can require it
  (`require_ai_approval`): the switch stays on and can't be turned off.
- **Where it's kept:** on this machine only (`local.ai.require_approval`), so
  a cloud backup never turns it off on another computer.

## Query the whole connection (local models)

With a local model (built-in, Ollama or LM Studio), the assistant is not
limited to the tab's database: it can read **all the databases of that
connection** to build a query that crosses them or to analyze them ("which
indexes are unused in any database?"). It does not receive everything up
front (it would not fit in the context): it asks for it as it needs it.

- **How it asks:** the prompt explains a DBine-specific format. The model
  answers only with `<tool>{"name": …, "arguments": {…}}</tool>`,
  DBine serves it and returns `<result>…</result>` (or `<error>`), and
  the model goes on. This format is used instead of each model's native tools
  because in the test Qwen2.5-Coder with llama.cpp did not generate native
  calls; the own format works the same with the three local providers.
- **What it can read without asking:** with a local model, the connection's
  databases, a database's objects, a table's structure (`describe_object`) and
  the usage of its indexes (`index_usage`). These are catalog reads that DBine
  does, not SQL from the model. With Claude Code or Codex, only the list of
  databases: their other catalog reads ask first (below).
- **What it reads only with your approval** (while [approvals](#approvals)
  are on; off, they run without asking): sample rows and **read-only**
  queries (`sample_rows`, `run_query`, `explain`). Before running each one,
  the chat shows a card with the model (for example "Qwen2.5-Coder 32B,
  local"), the connection › database and the exact query, with **Approve**,
  **Reject** and **Approve reads in this conversation**. If you reject it, the
  model receives an `<error>` and continues without that data. "Approve reads
  in this conversation" stops applying when another conversation starts or
  when the connection or database changes. Approving does not enable writes:
  where the engine supports it, the query runs as one statement in a
  read-only transaction the server enforces (`run_query`); elsewhere your
  approval in the chat is what lets it run, in a read-only session that
  rejects any change. "Approve reads in this conversation" is off at the
  start of each conversation and only that button turns it on. Which engines
  enforce reads: [engine-support.md](engine-support.md#server-enforced-reads-mcp-and-the-ai-assistant).
- **With what code:** the same tools as the [MCP server](mcp.md)
  (`assistant_call` in `src-tauri/src/mcp/tools.rs`): its own read-only
  sessions, write rejection, row and time limits. It does not depend on the
  MCP configuration, and it applies only to the tab's connection (it does not
  see other connections). Each read is recorded in the MCP activity as
  "DBine assistant", saying whether the server enforced it, it was
  approved in the chat or it ran without asking (approvals off). The
  exchange itself (asking, answering, the limits) is
  `src-tauri/src/commands/ai_loop.rs`, which the scheduled agent step shares.
- **Limits:** up to 12 reads per answer; a repeated query is not run again.
  Each result is trimmed to 12,000 characters.
- **In the chat:** while it reads you see "Querying the connection: structure
  of ventas.clientes in tenant-compras…", and below the answer, folded, the
  list of what it queried. The `<tool>` lines are not shown.
- **Models:** it is available with any. With the request "analyze the indexes
  of the databases and tell me which one is redundant", the 32B and the 7B
  listed the databases, read each one's index usage and answered correctly;
  the 3B used the tools but went off on tangents (plans of invented queries).
- **How it recognizes the request:** besides `<tool>`, it accepts
  `<herramienta>` (what earlier versions asked for), `<tool_call>`, a ```` ```json ```` block or a loose `{"name", "arguments"}`
  object after text, which is what small models sometimes write; that text is
  not shown in the chat. `index_usage` without `object` summarizes the whole
  database (up to 400 tables or 2 minutes).
- **Claude Code and Codex:** they get the same `<tool>` protocol with the
  catalog tools only (`list_databases`, `list_objects`, `describe_object`,
  `index_usage`), on any database of the tab's connection, and only when the
  model asks: nothing of the other databases is sent ahead. `sample_rows`,
  `run_query` and `explain` are not in their list and, if asked anyway, come
  back as an `<error>` without running: no row leaves the machine. Each
  catalog read they ask for (all but `list_databases`) shows the approval
  card first, with the tool and its arguments: which database and object the
  model names reaches the server, and the model may be following text that
  server wrote (a comment, an object's name), with Codex after reading files
  on this computer. "Approve reads in this conversation" covers these too,
  and with approvals off they don't ask. They may also run a change with
  `execute` (above): they only learn whether it worked. An engine error from
  any tool reaches them as a plain failure; its text shows under the call in
  the chat.
  Each call is a new process (`--no-session-persistence`), so the follow-up
  carries the conversation so far, with each tool call and its result.
- **Another database:** a tool that names a database other than the tab's is
  checked against the connection's list first (the explorer's cached one).
  One that isn't there, or isn't visible to the connection's user, comes back
  as an `<error>` naming it and the databases there are; a read of another
  database that fails (no permission) says so too. When the list can't be
  read, the tool is refused and only the tab's database can be read; an
  engine without databases (an empty list) reads the tab's. Nothing switches
  the tab's database.
- **Text from the server:** names, comments, definitions and errors the
  server wrote reach the model with DBine's own tags (`<result>`, `<tool>`,
  `<structure>`…) and conversation turns (`[User]`) defused, so they can't
  end a result, ask for a tool or speak as the user.

## Providers

Models and providers are set up in one place, **Settings › AI assistant** (also
"AI assistant" in the command palette). The chat's header only switches among the models that are
ready; with none, the chat and the optimizer open that section.

DBine has no AI service of its own. It uses what is on the machine, in this
order, or a provider with the user's own API key:

| Provider | What it is | Privacy |
|---|---|---|
| **Built into DBine** | llama.cpp inside the app (Metal on Mac) with Qwen2.5-Coder 3B, 7B or 32B, downloaded once | Local: nothing leaves the machine |
| **Ollama** | local server (`localhost:11434` or `OLLAMA_HOST`) | Local |
| **Claude Code** | the `claude` CLI with the user's account | The question, the structure, the editor, the metadata the model asks for and the code of the changes it asks to run go to Anthropic; never rows, except the rows a scheduled agent step reads when that step allows sending data |
| **Codex** | the `codex` CLI with the user's account | Same, to OpenAI |
| **LM Studio** | local OpenAI-compatible server (`localhost:1234`) | Local |
| **OpenAI, Anthropic, Azure OpenAI, Google Gemini, xAI Grok, OpenAI-compatible** | the provider's API with the user's own key ([below](#your-own-api-key)) | The question, the structure, the editor, the metadata the model asks for and the code of the changes it asks to run go to that provider; never rows, except the rows a scheduled agent step reads when that step allows sending data |

**Detection:**
- An app opened from the Finder does not inherit the terminal's PATH. That is
  why the login shell's PATH is read once and the usual folders are added
  (Homebrew, global npm, mise, asdf, nvm…).
- If Ollama is installed but closed, it offers to open it.
- If Ollama is open but has no models, it offers to download
  `qwen2.5-coder:7b`, or `qwen2.5-coder:32b` from 48 GB of RAM.

**With nothing installed:** downloading the built-in model is recommended.
The largest one the machine's RAM can handle comfortably is marked as
recommended: the 7B from 16 GB and the 32B from 48 GB. Whoever already uses a
smaller one than the recommended sees a notice in the chat to download it
("Not now" hides it for that model).

**Why those models.** In a test on 2026-10-03 (MacBook M5 Max), real SQL
Server queries across databases (`[database].schema.table`, with brackets
because of the hyphens) only came out right with the 32B: the 3B, the 7B and
the 14B named the database or the schema wrong, and Qwen3-30B-A3B spent the
answer thinking. The 14B did not perform better than the 7B, so it is not in
the catalog. In the same test, 24 legitimate requests that sound sensitive
(passwords, permissions, personal data, deletions) had no refusals with any
model.

### Your own API key

**Settings › AI assistant** › **With your API key**: paste a key and the
assistant uses that provider. **The provider bills the user's account** for
what is used; AddLayer charges nothing and sees nothing of it.

| Provider | Address | Key |
|---|---|---|
| **OpenAI** | `https://api.openai.com/v1` | `Authorization: Bearer` |
| **Anthropic** | `https://api.anthropic.com` (Messages API) | `x-api-key` and `anthropic-version: 2026-10-21` |
| **Azure OpenAI** | the resource's endpoint (`https://<resource>.openai.azure.com`); DBine adds `/openai/v1` | `api-key` |
| **Google Gemini** | `https://generativelanguage.googleapis.com/v1beta/openai` | `Authorization: Bearer` |
| **xAI Grok** | `https://api.x.ai/v1` | `Authorization: Bearer` |
| **Compatible with OpenAI** | the URL the user gives (OpenRouter, Mistral, DeepSeek, Groq, a company gateway, vLLM…) | `Authorization: Bearer`, optional |

- **The key** goes to DBine's encrypted vault on this machine (the same as
  connections' passwords, `ai-key:<provider>`). It never goes in the state
  file, the logs, an error or the cloud backup: each machine has its own. The
  URL and the model typed are settings and travel with the backup.
- **Models:** listed from the provider (`/models`), newest first, without
  embedding, speech or image models; a model can be typed by hand (Azure: the
  deployment's name, since Azure lists models, not deployments). **Probar**
  checks the key with the list; for an Azure deployment typed by hand it asks
  it a one-word question.
- **Errors:** a refused key (401/403) gets DBine's own message; any other
  error, the provider's message with the key hidden if it was quoted.
- **Anthropic:** streamed Messages API without `temperature`, `top_p`, `top_k`
  or `thinking` (the current models think adaptively). The default model is
  `claude-opus-5-5`. On the models that support it (Claude Fable 5.2 and 5.1,
  Opus 5.5 and 5, Sonnet 5.5) the request asks for a server-side fallback
  (`fallbacks: "default"`, beta `server-side-fallback-2026-07-01`): when the
  model's safety classifier declines a legitimate request, Anthropic answers
  with another model in the same call instead of ending the answer. A refusal
  that stands is shown as such. An older model whose output cap is lower
  than 64,000 tokens gets the request again with 8,192.
- **What is sent:** the same as with Claude Code or Codex: the question, the
  engine, the structure, the editor's text and the last error, and the
  catalog reads the model asks for. Never rows: these are remote models,
  so the data tools stay off for them.
- **Company connections:** when the company doesn't allow the assistant on its
  connections (`allow_ai`), these providers are refused too.

### Claude Code and Codex, without their own tools

Each answer is a new process that runs in an empty temporary folder.

- **Claude Code:** `claude -p --output-format stream-json --include-partial-messages --tools "" --strict-mcp-config --setting-sources "" --no-session-persistence --system-prompt-file …`.
  It has no tools or MCP servers of its own (DBine's catalog tools go
  through the `<tool>` text protocol), and it does not load the user's
  configuration, so its hooks do not run.
- **Codex:** `codex exec --json --skip-git-repo-check --sandbox read-only -C <empty folder> -`.

### Built-in model

- **Nothing inside the app:** neither the model nor llama.cpp come in the
  installer. Whoever uses Claude Code, Codex, Ollama or LM Studio downloads
  nothing.
- **Engine:** the official llama.cpp build for the platform (release
  `b11213` of github.com/ggml-org/llama.cpp, fixed size and SHA-256 in
  `crates/dbine-ai/src/embedded.rs`): Metal on macOS, CPU on Windows and
  Linux. It weighs between 11 and 19 MB and is stored in
  `models/llama.cpp-<release>/`.
- **When it is downloaded:** together with the first model, in the same
  progress bar. If the model was already on disk (earlier installs), in the
  first chat: the message shows "Downloading the AI engine, just this once…
  45 %".
- **How it runs:** its `llama-server` as a child process, listening only on
  `127.0.0.1` on a free port and with a random API key per start. The chat
  goes through its OpenAI-compatible API (the same client as LM Studio), with
  temperature 0.2 and up to 3072 tokens of answer. The model stays loaded
  between answers; when another is chosen, the server restarts with it.
- **Models:** the official Qwen GGUFs (Q4_K_M) are stored in `models/` inside
  the app's data folder. The download can be paused and resumed, and the
  SHA-256 is verified before using the file.
- **Chat template:** applied by `llama-server` from the GGUF file itself; it
  is not handwritten.
- **Shutdown:** the app stops the server on exit. If the app closed abruptly,
  the next engine start terminates the server that was left alive (its PID is
  kept in `server.pid`).
- **Windows:** `llama-server` needs Microsoft's Visual C++ runtime. If it is
  missing, the chat explains it and asks to install "Microsoft Visual C++
  Redistributable".
- **End-to-end test:**
  `DBINE_TEST_MODELS=<folder with a model> cargo test -p dbine-ai -- --ignored`
  downloads the engine into that folder and chats with the model.
- **When updating llama.cpp:** change `ENGINE_TAG` and the names, sizes and
  SHA-256 of `ENGINE` in `embedded.rs`.

## Context that goes with each question

It is built in `src-tauri/src/commands/ai.rs`:

- **Language:** every instruction to the model (the rules, the tools, the
  hints, the optimizer's format, the Claude Code and Codex framing) is in the
  UI language: one file per language in `crates/dbine-ai/prompts/<lang>.json`
  (Spanish is the source; a test checks that every language has the same
  keys, placeholders and tags). Unknown languages get English. The model is
  told to answer in that language unless the user writes in another one. The
  tags DBine reads the answer by (`<tool>`, `<alternative>`…) are the same in
  every language.

- **Engine and language:** SQL with its dialect, CQL, JSON/Mongo, Redis, Flux
  or Cypher. Also the current database and whether the connection is
  read-only.
- **With a local model:** only the names of the tables, views and routines of
  the tab's database (up to 400, with the number of those left out), from the
  list the explorer already has. The columns, keys and indexes are requested
  by the model with the catalog tools (see "Query the whole connection"),
  without approval. There is no checkbox to turn it off: it is lightweight,
  it comes from the cache and llama.cpp reuses what it already processed of
  the same text.
- **With Claude Code or Codex**, the compact structure of the tab's database
  (other databases through the catalog tools, when asked):
  - It comes from `database_schema`, so it works with all the drivers that
    implement it. It is cached for 10 minutes.
  - Compact format: `schema.table(col type PK, col type NOT NULL, …)` and
    their FKs.
  - If it does not fit whole, the tables named in the question, in the editor
    or in the tab go first, and of the rest only the name.
  - Cap: about 150,000 characters.
- **Editor:** the text of the open query, the selection and the error of the
  last run.
- **Dialect hints** (SQL Server, PostgreSQL, MySQL, Oracle, SQLite, Power BI
  (DAX)): how names
  are quoted, how a table from another database is named and how rows are
  limited, which is where small models get it wrong the most. In DAX (Power
  BI) the hint says DAX is not SQL, that `EVALUATE` returns a table, how
  tables, columns and measures are written and their quotes and brackets
  doubled, `DEFINE MEASURE` and `VAR`, `TOPN`, `SUMMARIZECOLUMNS` and
  `CALCULATETABLE`, how `BLANK` compares, to use the model's measures, and
  that DAX queries only read.
- **Data rows are never sent** with the question. A local model gets the
  rows it reads through the tools; a remote one never does in the chat.
- **Contexts:** the user's notes, see the next section.

## Contexts

Notes the assistant gets in every new message, so nobody repeats them: how to
answer, and what the schema doesn't say ("`estado = 3` means cancelled"). They
apply on every engine and with every model.

- **Where they live:**
  - **Settings › AI assistant:** one text for every conversation
    (`ai.instructions`, it travels with sync).
  - **Contexts node of a connection:** for all its databases. Engines without
    databases have only the node below.
  - **Contexts node of a database:** only for that database. It follows a
    rename of the database.
- **Each context** has a name, a text and an on/off switch, and opens in a tab.
  It is saved as it is written, in the state database (`contexts` table).
  Contexts travel in backups and sync, like saved queries.
- **In the chat:** the panel lists the ones in use. A click turns one off for
  that conversation only.
- **Order:** the Settings text, the connection's, the database's. They go
  before DBine's reminder and tools, so DBine's rules come last.
- **Guidance, not permission:** the model is told so, and nothing depends on
  it. Reads still need the approval described above, writes stay forbidden and
  the catalog limits of remote models don't change, because all of that is
  enforced in code. Contexts don't reach the optimizer, whose answers DBine
  parses by their tags.
- **Size:** up to 6,000 characters in total with a local model and 40,000 with
  Claude Code or Codex. A context that doesn't fit stays out whole, the widest
  first, and the chat names it under the question. None is cut.
- **Privacy:** with Claude Code, Codex or an API key they go to that provider with the
  rest of the prompt. The tab and Settings warn against writing secrets in them;
  DBine doesn't inspect the text.
- **Files:** there is no `AGENTS.md`-style file: nothing in a folder can add
  instructions to the assistant.

## Tasks outside the chat

Some screens ask the AI one thing and use the answer: the optimizer's
alternatives, renames in schema compare, and the explanation, filters and key
of data compare. They go through `src-tauri/src/commands/ai_task.rs`:

- They use the provider and model chosen in the panel.
- The instructions come from `crates/dbine-ai/prompts/<lang>.json`, in the UI
  language.
- The answer is in a format DBine reads (JSON or tags). An answer it can't
  read goes back to the model once, with what was wrong.
- `ai_task_cancel { run_id }` stops one.
- They send only what DBine already computed: names, types, counts, the
  script. Never a row's values.
- They don't use the chat's tools, so they read nothing from the database.
  Contexts don't go with them either, as with the optimizer.

Screens that need reads or a conversation use the chat instead. Schema
compare's script review and the notebooks' **Explain** send a prepared
question to the panel. Its reads then ask for approval as usual.

The scheduled tasks' [AI agent step](scheduled-tasks.md#ai-agent) is not one
of these: it uses the chat's tools and tool loop, on the connections the
step names.

`DBINE_AI_LIVE_MODEL=<an Ollama model> cargo test -p dbine ai_task_live --
--ignored --nocapture` tries the prompts against a real local model.

## Slash commands in the editor

In a query tab, typing `/` and a letter at the start of an empty line opens a menu of commands; **⌘K** (Ctrl+K) opens the same menu on any engine without typing a symbol.

| Command | What it does |
|---|---|
| `/ai <request>` | Opens the AI panel and sends the request with the editor's context (as if typed in the chat). Enter on the line sends it |
| `/explain` | Asks the AI to explain the editor's query (or the selection) |
| `/fix` | Asks the AI to explain the last run's error and propose the corrected query |
| `/optimize` | Opens the query optimizer on the selection or the statement at the cursor |
| `/format` | Formats the query (⇧⌥F) |
| `/plan` | Runs the estimated plan (⌘L) |

- **The AI's answers are proposals:** `/ai`, `/explain` and `/fix` use the chat, with its approval rules (see "Main rule" above); nothing runs by itself. They use the model chosen in Settings › AI assistant, and send what the chat sends.
- **The command's line is removed** from the text when it runs.
- **It never fires inside code:** the menu opens only for `/` plus a letter alone on the line, so division, comments and a lone `/` are left alone. The engines whose consoles start lines with a slash (Elasticsearch, OpenSearch, Solr, Qdrant, Chroma, Pinecone, CouchDB, Milvus, Faiss) and Oracle (where a lone `/` runs the buffer) don't have the typed menu; ⌘K is not available there either, use the AI panel (⌘I).
- Query tabs only: not in opened files or other editors.

## Fixing a failed query

When a query fails, the **Messages** tab of its results shows **Analizar con
IA** under the error. Nothing is automatic: the model is asked only on the click
(a local model can take 30 seconds).

- **What is sent:** the SQL that ran (the statement, the selection or the whole
  editor, whichever ran), the engine and dialect, the exact error message and
  the context the chat already sends for that tab: the connection's structure
  (a local model also gets the compact structure here, the tables the SQL names
  first, because it has no tools to ask for columns with) and the user's
  contexts. **Never rows.** The error text is the server's own and may quote a
  value (`Duplicate entry 'x@y.com'`), as in the chat's "last error".
- **Same plumbing as the chat:** the `ai_fix_error` command (`ai.rs`) uses the
  same provider and model, the same `build_system`, and `ai_cancel`, but no
  tools and no reads: one answer, streamed as `ai-delta` events. Without a
  provider, the button says so and opens the assistant's panel.
- **Enterprise:** `refuse_ai_if_not_allowed` runs first, so a managed
  (`ent-`) connection follows the company's `allow_ai` policy, as in the chat.
- **The wait:** the card shows the model, the seconds and **Cancelar**, which
  stops the request; nothing is applied. The answer streams with Ollama, LM
  Studio, the built-in model and Claude Code; Codex answers whole, so it shows
  only the progress until the end.
- **The answer:** `<explanation>…</explanation>` and one fenced code block
  (`web/src/composables/fixError.ts` builds the question and reads it, also while
  it streams). Without a readable corrected query, only the explanation shows.
- **The correction is a proposal in the editor** (`composables/editorProposal.ts`,
  `CodeEditor.proposeEdit`): removed text in red, added text in green, with
  **Aceptar** / **Rechazar** on each change and **Aceptar todo** /
  **Rechazar todo** in a bar. The editor's text is not touched until a change is
  accepted; accepting edits only the text (⌘Z reverts it), rejecting leaves it
  as it was. If the user edits the text, or the text at the place where the
  query ran is no longer the query that failed, the proposal is dropped and the
  card says so. A correction that changes data or structure shows the same fixed
  warning as the chat's code blocks. It is never run.
- **Why not `@codemirror/merge`:** its unified view diffs the *document* against
  an original, so the corrected text would have to sit in the document (and in
  the saved query's autosave) before the user accepts it. The diff here
  (`composables/textDiff.ts`, on words) is drawn with decorations over the
  untouched text.

## If the model refuses

A small model sometimes answers "Sorry, I can't help you with that" to a
legitimate request about the user's own database. If the answer is short,
brings no code and apologizes or says it can't (in any of DBine's ten UI
languages), DBine asks again just once, adding to the
prompt that the request is legitimate and that the user decides what to run.
The chat shows "Asking again…" and replaces the refusal with the new answer.

Below each question it shows what context traveled; for example,
"SQLite · 2 tables · editor" (with a local model, "· 48 objects").

## Vectors

The assistant sees each vector index's algorithm, distance and parameters and
can write the similarity query that fits. Details:
[vectors.md](vectors.md#ai-assistant-and-mcp).

The providers set up here also turn text into vectors for the
[vector search](vectors.md#vector-search): the built-in embedding models,
Ollama, LM Studio, OpenAI, Azure OpenAI, Google Gemini, xAI and
OpenAI-compatible servers. Anthropic and the Claude Code and Codex CLIs can't
(they have no embeddings API or only chat). Only the text to search goes to
the provider.

## Preferences

They travel with sync:

- `ai.provider`
- `ai.model.<provider>`

The conversation stays on the machine (the last 60 entries). "New
conversation" does not delete it: it moves it to the **History** (the clock
icon in the panel header), which keeps the last 50 conversations with their
first question as the title. From there one is resumed (the current one goes
to the history) or one or all are deleted.

Conversations can quote rows the assistant read, so they're kept encrypted
on disk and can't be read outside DBine:
- **Storage:** two files in the `sealed/` folder next to DBine's vault, one
  for the current conversation and one for the history. They're encrypted
  with AES-256-GCM under a random 256-bit key created once and kept in the
  vault. Only the user can read them (mode 0600).
- **If the files can't be opened** (the vault was reset, or a file was
  changed), they're deleted and the assistant starts empty.
- **Without a vault** (no system keychain), nothing is written:
  conversations stay in memory until DBine closes, and the history panel
  says so.
- **Earlier versions** kept conversations in the webview's local storage, in
  the clear. The first start moves them into the encrypted files and removes
  them from there.
- **Size:** if the history grows too large for its file (32 MB), the oldest
  conversations are dropped first.

## Commands

| Command | args | What it does |
|---|---|---|
| `ai_detect` | — | Providers, built-in model catalog and recommended one |
| `ai_chat` | `{ chat_id, provider, model, messages, context }` | Answers streaming (events `ai-delta` and `ai-status`) |
| `ai_fix_error` | `{ chat_id, provider, model, messages, context, ui_language, with_structure }` | "Analizar con IA" on a failed query: one answer without tools, streaming (`ai-delta`) |
| `ai_cancel` | `{ id }` | Stops a chat, a failed-query analysis or pauses a download |
| `ai_download_model` | `{ id }` | Downloads a built-in model (event `ai-download`) |
| `ai_delete_model` | `{ id }` | Deletes a built-in model |
| `ai_start_ollama` | — | Opens Ollama and waits for it to respond |
| `ai_pull_ollama` | `{ id }` | `ollama pull` with progress |
| `ai_task_cancel` | `{ run_id }` | Stops a one-shot task (renames, explanation, filters, key) |
| `ai_api_save` | `{ provider, key, url, model }` | Saves an API-key provider: the key to the vault (empty keeps it), the URL and model to the settings |
| `ai_api_remove` | `{ provider }` | Removes its key and settings from this machine |
| `ai_api_test` | `{ provider, key, url, model }` | "Probar": the form's values, else the saved ones, against the provider |
| `ai_approve` | `{ request_id, decision }` | The answer to a card in the chat: `approve`, `approve_all` (reads only) or `reject` |
| `ai_approval_setting` | — | `{ required, locked }`: whether the AI waits for approval, and whether the company locks it on |
| `ai_set_approval_setting` | `{ required }` | Turns approvals on or off (refused off while the company locks it) |

To try a provider from the terminal:

```sh
cargo run -p dbine-ai --features embedded --example ask -- embedded qwen2.5-coder-3b "question"
cargo run -p dbine-ai --example ask -- detect
```
