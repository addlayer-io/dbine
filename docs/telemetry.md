# Telemetry

DBine sends **anonymous** usage data. It's used to know how much the tool is
used, which database engines are worth prioritizing and which operating
systems it runs on.

## How to turn it off

- It is **on by default**. On first launch, a notice explains what is sent and
  what isn't, and how to turn it off. It comes after the offer to import
  connections from other tools, when there is one.
- It is turned off in **Settings › General › Share anonymous usage data**.
  From that moment nothing more is sent.
- It is just another preference: it travels with sync to the same user's
  other machines.
- To turn it off on a whole machine (managed installations), the environment
  variable `DO_NOT_TRACK=1` or `DBINE_TELEMETRY=0` is enough. With either one
  no event goes out, whatever the settings say.
  (Automatic updates have their own switch for managed machines,
  `DBINE_AUTO_UPDATE=0`: [`updates.md`](updates.md).)
- Whoever had declined it in an earlier version (when the app asked) still has
  it off.

## What is sent

Four events, nothing else:

| Event | When | Own data |
|---|---|---|
| `app_started` | once per day the app is used, for all its windows | `first_run`: `true` only on the first launch after installing (absent otherwise) |
| `connection_opened` | the first time each engine is connected to in a day | `engine`: the driver id (`postgres`, `sqlserver`, `redis`…) |
| `module_opened` | the first time each module is shown in a day | `module`: the tab type (`query`, `object`, `designer`, `diagram`, `monitor`, `profiler`, `migration`, `connection`, `compare`, `configCompare`, `dataCompare`, `security`, `backups`, `indexes`, `dependencies`, `file`, `fileDiff`, `notebook`, `queryBuilder`, `search`, `context`, `health`, `optimizer`, `subset`, `scheduledTask`, `serverJob`, `schedulerObject`, `schedulerLog`) or the side panel (`ai`, `projects`, `library`, `history`, `scheduled`, `findInFiles`) |
| `feature_used` | the first time each feature is used in a day | `feature`: `ai_message` (a question to the assistant), `mcp_tool` (an MCP client used a tool), `schema_sync` (a schema sync was applied), `data_sync` (data), `migration_run` (a migration was run), `multi_db_run` (a query on several databases), `sample_opened` (a sample database was connected to), `sample_tour` (the sample databases' tour was opened). With `ai_message`, also `provider`: the provider type (`embedded`, `ollama`, `lm_studio`, `claude_code`, `codex`, `openai`, `anthropic`, `azure_openai`, `gemini`, `xai`, `openai_compatible`), never the model, the URL, the key or the text |

With `connection_opened` and `module_opened` you see which engines and
modules are really used, and which never appear; with `feature_used`, whether
features are used beyond opening their screen. In Aptabase, the properties
(`first_run`, `engine`, `module`, `feature`, `provider`) are seen by opening
each event.

A day of use counts like a launch. When DBine stays open from one day to the
next (a laptop that sleeps instead of closing it), the first click or key of
the new day sends `app_started` again, and what's on screen counts again for
that day: the tab shown, the open side panel and the connected engines. With
nobody using it, an app left open sends nothing. The day is the computer's
local calendar day.

`first_run` tells new installations from people coming back, without any
identifier: it is `true` when the first-launch notice is still due, so a
machine that already had DBine, or gets its preferences from a backup, doesn't
send it.

Each event also carries:

- the DBine version;
- the operating system and its version (`macOS 26.0`, `Windows 10.0.26100`,
  `ubuntu 24.04`);
- the app's language;
- whether it is a development build (those events are seen separately and
  don't mix with the released app's);
- a random session id, which changes on each run and after 4 hours without
  use.

The country is deduced by the service from the connection; **the IP is not
stored**.

## What is never sent

- Names of connections, servers, ports, users, databases, tables or schemas.
- Queries, results or any data from the databases.
- Passwords or secrets.
- Any identifier of the user, the machine or the installation.

The list is fixed in the app's code, not in the interface:
`src-tauri/src/commands/telemetry.rs` discards any event that isn't one of
the four above, any engine that isn't a known driver and any module, feature
or provider that isn't in its lists.

## When it can't be sent

If Aptabase doesn't answer, answers with a server error or asks to slow down
(offline, DNS, timeout, 5xx, 429), the event is retried after 1, 2, 3, 5, 8,
13 and 21 minutes (53 minutes in all), keeping its original time, and then
dropped. Turning telemetry off stops the pending retries. Other answers (a
rejected event) aren't retried. Retries live in memory: closing DBine drops
them. Each failure is logged (`telemetry event not sent…`) without anything
identifying.

## Where it is stored

In [Aptabase](https://aptabase.com), an open-source analytics service built
with privacy in mind, in its United States region. If there is no internet
connection, the event is discarded: it isn't kept for later.
