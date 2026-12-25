# Telemetry

DBine counts, anonymously, how many installations are used each day. It's
used to know how many people use the tool and on which operating systems.
Nothing else: it doesn't report which engines, modules or features are used.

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
  nothing goes out, whatever the settings say.
  (Automatic updates have their own switch for managed machines,
  `DBINE_AUTO_UPDATE=0`: [`updates.md`](updates.md).)
- Whoever had declined it in an earlier version (when the app asked) still has
  it off.

## What is sent

One request per day the app is used, for all its windows, to
`https://telemetry.dbine.com/api/v1/active`:

| Field | What it is |
|---|---|
| `id` | A random 32-character number the app makes up for the day and forgets the next. It only keeps one installation from counting twice in a day (closing and reopening DBine the same day sends the same one); it can't be followed from one day to the next. |
| `app` | The DBine version. |
| `os` | The operating system and its version (`macOS 26.0`, `Windows 10.0.26100`, `ubuntu 24.04`). |
| `lang` | The app's language. |
| `first` | `true` only on the first launch after installing (absent otherwise). It tells new installations from people coming back: it is `true` when the first-launch notice is still due, so a machine that already had DBine, or gets its preferences from a backup, doesn't send it. |

The country is deduced by Cloudflare from the connection. **The IP is not
read or stored**, and the request body isn't logged.

A day of use counts like a launch. When DBine stays open from one day to the
next (a laptop that sleeps instead of closing it), the first click or key of
the new day sends the request again. With nobody using it, an app left open
sends nothing. The day is the UTC calendar day.

## What is never sent

- Names of connections, servers, ports, users, databases, tables or schemas.
- Queries, results or any data from the databases.
- Passwords or secrets.
- Which engines, modules or features are used.
- Any identifier of the user, the machine or the installation that lasts more
  than one day.

The list is fixed in the app's code, not in the interface:
`src-tauri/src/commands/telemetry.rs` builds the request from the fields
above and discards any event that isn't the daily one.

## When it can't be sent

If the counter doesn't answer, answers with a server error or asks to slow
down (offline, DNS, timeout, 5xx, 429), the request is retried after 1, 2, 3,
5, 8, 13 and 21 minutes (53 minutes in all) and then dropped. Turning
telemetry off stops the pending retries. Other answers (a rejected request)
aren't retried. Retries live in memory: closing DBine drops them. Each
failure is logged (`telemetry event not sent…`) without anything identifying.

## Where it is stored

In a Cloudflare Worker and D1 database that AddLayer runs (`dbine-telemetry`,
source in the corporate repository), one row per day and id with the fields
above and the country; rows older than 400 days are deleted. If there is no
internet connection, nothing is sent and nothing is kept for later.

DBine used to send more detailed usage data (engines, modules and features)
to Aptabase; that was removed and nothing is sent there any more.
