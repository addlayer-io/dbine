# SSH tunnels

A connection can reach its server through an SSH server (a bastion), and
optionally pass through other bastions first. It's for databases that are
only reachable from inside a network.

Other ways to the server, in the same tab: AWS SSM Session Manager and
Kubernetes port forwarding ([`networking.md`](networking.md)). A connection
uses one of them at most.

## How to use it

In the connection form, the **SSH tunnel** panel:

- **SSH server**, **port** (22 if left empty) and **SSH user**.
- **Authentication**:
  - **Password**.
  - **Private key**: the file (OpenSSH or PEM; `~` works) and its passphrase,
    if it has one. An RSA key signs with SHA-256 or SHA-512 (`rsa-sha2-256`,
    `rsa-sha2-512`), in AWS-LC; a server that only accepts `ssh-rsa` (SHA-1)
    needs an Ed25519 or ECDSA key, or the agent.
  - **SSH agent**: the keys loaded in the agent (`ssh-agent`, 1Password,
    Windows' OpenSSH agent).
- **Jump hosts** (optional): SSH servers to go through first, in order, like
  `user@bastion1:22, bastion2`. If they don't give a user or port, the SSH
  user and 22 are used. They use the same authentication.

The database server and its port are written as usual, as the last SSH server
sees them (for example, `db.internal:5432`).

### From `~/.ssh/config`

Instead of loading the SSH side by hand, **SSH server from** can point to a
`Host` of `~/.ssh/config`: pick it from the list or type it. The panel shows
the way it resolves to, with each server and user.

```sshconfig
Host demo-bastion
    HostName bastion.example.test
    User jump_user
    IdentityFile ~/.ssh/demo_key

Host demo-internal
    HostName 10.10.0.20
    User tunnel_user
    IdentityFile ~/.ssh/demo_key
    ProxyJump demo-bastion
```

Choosing `demo-internal` is enough: DBine goes through `demo-bastion` first.

- **OpenSSH resolves it**, with `ssh -G`, which connects to nothing. So
  `Include`, `Match`, `Host` patterns and the precedence between them work as
  in a terminal, and DBine needs the `ssh` program to be installed. The Flathub
  build may not have it: there, load the server by hand. Its sandbox doesn't
  reach the system's programs either, so a `ProxyCommand` may not run there.
- **Used from the answer:** `HostName`, `User`, `Port`, `IdentityFile`,
  `IdentitiesOnly`, `IdentityAgent`, `ProxyCommand` and `ProxyJump`, with references to other
  aliases and chains of up to 8 servers. In `ssh -J a,b`'s order: `b` is reached
  through `a` whatever its own `ProxyJump` says, and `a` follows its own.
- **Each server signs in with its own user and keys.** As OpenSSH does: first
  the agent's keys, those of `IdentityFile` first, and with `IdentitiesOnly`
  only those; then the key files. A file that doesn't exist is skipped.
- **Passphrases:** a key with a passphrase that isn't in the agent uses the
  panel's passphrase, which is tried on every key of the way. Keys with
  different passphrases have to be in the agent (`ssh-add`). There's no password
  sign-in with an alias.
- **`ProxyCommand`:** the first server is reached through the program it names
  (`ssh -W %h:%p demo-bastion`, `aws ssm start-session …`, `cloudflared …`), with
  `%h`, `%p`, `%r`, `%n`, `%d`, `%u` and `%%`. It runs through the login shell, so
  `PATH` is the terminal's.
  - It runs only after a yes: DBine shows the exact command, and asks again
    if it changes. The confirmation stays on this machine; another machine
    asks for itself.
  - It lives as long as the tunnel, and goes with it.
  - It has no terminal: one that asks for a password or a code stops at 20
    seconds, and the error shows what it said on its standard error.
  - On a server in the middle of a `ProxyJump` chain it doesn't run: that
    server is reached through the one before, as with `ssh -J`.
- **Read on each connect:** when a tunnel opens. A tunnel already open stays as
  it is until the connection reconnects.
- **Server keys stay DBine's:** each server is verified as described below, by
  the server the alias resolves to. `StrictHostKeyChecking`,
  `UserKnownHostsFile` and `HostKeyAlias` aren't used: a server that's only in
  another `known_hosts` file asks for its key to be accepted.
- **Not used:** certificates (`CertificateFile`) and every other setting of the
  file.
- **A connection that comes from another machine** (sync, a backup) keeps the
  alias: if this machine's files don't mention it, the connection says so.
- The alias is checked before it reaches `ssh`: it can't start with `-` or hold
  anything but letters, digits and `.` `_` `-` `:` `+`.

The panel appears on engines that connect over the network. It doesn't appear
on those that use a local file (SQLite, DuckDB, etc.).

## Server verification

The first time DBine connects to an SSH server it shows the fingerprint of
its key (`SHA256:…`) and asks whether to trust it. It must be compared with
the one the server administrator gives. The accepted fingerprint is saved in
the connection together with the server it was accepted for
(`[host]:port SHA256:…`), and the form's SSH section lists the verified
servers, each with its fingerprint and a "Forget" action.

- `~/.ssh/known_hosts` is checked first. A server that is already there is
  accepted without asking.
- If a server's key doesn't match the one in `known_hosts`, the connection is
  rejected, even if that key was accepted in DBine: it may be another server
  impersonating it. The same happens when `known_hosts` only has keys of
  other types for that server. DBine asks the server first for the key types
  `known_hosts` holds for it (as OpenSSH does), so a server that still has
  the recorded key isn't rejected for this.
- If a server has a key accepted in DBine and presents a different one, the
  connection is rejected as well, never asked again: the message shows the
  server, the new fingerprint and the accepted one. If the server really
  changed its key, forget that server in the connection's SSH section, save,
  and connect again: DBine shows the new fingerprint to verify, as on the
  first connection. Accepting a key from that prompt never replaces one
  already accepted for the same server (the backend refuses it too).
- With jump hosts, each server is verified separately: a key accepted for one
  server (a bastion) is never accepted for another one (the next hop).
- Fingerprints saved by older versions (0.1.10 and before) don't say which
  server they were for, so they are no longer accepted: DBine asks once more
  for each server, and the old ones are dropped when a key is accepted.

## What is stored and where

- The configuration goes in the connection options (`ssh.enabled`,
  `ssh.host`, `ssh.port`, `ssh.user`, `ssh.auth`, `ssh.key_path`, `ssh.jump`,
  `ssh.trusted`). With an alias, `ssh.alias` takes the place of the servers,
  the user and the authentication: `~/.ssh/config` isn't copied anywhere.
- The SSH password and the key passphrase go to the system keychain, never to
  the state file or the logs. They are saved even if the connection doesn't
  save the database password: the "Save password" option refers to the
  database.
- When importing connections from other tools, the SSH tunnel comes with
  them, with its password or passphrase if the tool stored it.

## Profiles

The SSH side of a tunnel (servers and jump hosts, user, authentication and
verified server keys) can be saved once as a profile and used by many
connections: **Settings › SSH profiles** creates, edits and deletes them, and
the **SSH tunnel** tab of a connection picks one ("SSH settings") or keeps
its own.

- A connection using a profile stores only `ssh.enabled` and `ssh.profile`
  (the profile's id). Its database server (host and port) stays its own:
  that's where the tunnel goes.
- The profile is read when the connection connects, so editing it applies to
  every connection that uses it on its next connect.
- The profile's settings and its secrets' source definitions are in the
  state (`ssh_profiles` table); the password, passphrase and source tokens
  are in the keychain under the profile's id, never read back by the UI.
  Secret sources work as for a connection, confirmed per profile.
- Server keys accepted while connecting through a profile are saved in the
  profile: they belong to its SSH servers.
- **Save as profile…** turns a connection's own tunnel into a profile; the
  secrets it already had are copied to the profile's keychain entry on the
  backend.
- Deleting a profile in use first names the connections that use it; on
  confirmation each one gets a copy of the profile (settings, source
  definitions and secrets) as its own settings, so none is left without its
  tunnel.
- A duplicated connection keeps the reference. The cloud backup carries the
  profiles, and their secrets when a connection that uses them keeps its
  secrets. A notebook's Python export writes the profile's server and user
  (never its secrets), so it works where the profile doesn't exist. The phone
  app never receives profiles.

## How it works

- DBine opens a local port (on `127.0.0.1`, chosen by the system) and forwards
  it over SSH to the database server (`crates/dbine-tunnel`, with `russh`).
- Only processes of the user running DBine (DBine and its driver hosts) can
  use that port: every connection to it is checked against the system's
  socket tables (`/proc/net/tcp` on Linux, the processes' open sockets on
  macOS, the TCP table on Windows) and closed if it comes from another user
  or can't be attributed. Other accounts on the same machine can't reach the
  database with the user's SSH identity.
- The driver connects to that local port as if it were the server, so any
  engine that connects over the network works with a tunnel without knowing
  anything about SSH. There are no changes in the drivers.
- **One tunnel per connection:** all of the connection's sessions (explorer,
  tabs, exports, Profiler) use the same tunnel.
  - It opens the first time it's needed.
  - If the SSH session drops, it is reopened on the next connection.
  - It closes when disconnecting or editing the connection.
- Keepalives are sent every 30 s so a firewall doesn't cut an idle tunnel.

## Particularities

- **TLS:** with a tunnel, the driver connects to `127.0.0.1`. If the database
  requires TLS and verifies that the certificate matches the server name, that
  verification fails. In that case you must turn on "Trust the server
  certificate" or, if the driver allows it, give the expected name.
- **Addresses in URLs:** on engines that use a URL as the server (for
  example, `https://es.internal:9200`), the tunnel replaces only the URL's
  host and port.
- Engines that connect to cloud services over HTTPS with a fixed name
  (BigQuery, Snowflake, Cosmos DB, DynamoDB…) usually don't need a tunnel. If
  one is configured, the same TLS considerations apply.
