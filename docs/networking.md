# AWS SSM and Kubernetes port forwarding

Besides an [SSH tunnel](ssh-tunnels.md), a connection can reach its server in
two more ways, for databases that are only reachable from inside a cloud
network or a cluster:

- **AWS SSM Session Manager:** a port forwarded through a managed node of AWS
  Systems Manager, with no SSH server and no open inbound port.
- **Kubernetes:** `kubectl port-forward` to a pod, a service or a deployment.

Both are in the connection form's **Tunnel** tab, under the SSH tunnel. Only
one of the three can be on: turning one on turns the others off. They work
with every engine that connects to a server over the network (the same ones
as the SSH tunnel, see [`engine-support.md`](engine-support.md#ssh-tunnel-aws-ssm-and-kubernetes)):
the driver gets `127.0.0.1` and a local port, so nothing changes in the
drivers.

## AWS SSM Session Manager

Fields:

- **Managed node:** the instance id (`i-0123456789abcdef0`, or `mi-…` for a
  hybrid node).
- **AWS profile** (optional): a profile of `~/.aws/config`. Empty: the
  default one (or `AWS_PROFILE`).
- **Region** (optional). Empty: the profile's.

The database server and port are the ones in the **General** tab, and they
decide which SSM document DBine uses. The form shows it:

| Server in the General tab | Document | Forwards to |
|---|---|---|
| Empty, `localhost`, `127.x.x.x` or `::1` | `AWS-StartPortForwardingSession` | The port on the managed node itself |
| Any other host (an RDS endpoint, `db.internal`, a private IP) | `AWS-StartPortForwardingSessionToRemoteHost` | That host and port, from the managed node |

On connect DBine runs:

```
aws ssm start-session --target <node> --document-name <document> \
  --parameters '{"host":["<server>"],"portNumber":["<port>"],"localPortNumber":["<free local port>"]}'
```

with the profile and region in the process's environment (`AWS_PROFILE`,
`AWS_REGION`), never on the command line. AWS credentials come from the
profile as the AWS CLI resolves them (keys, SSO, `credential_process`, a role):
DBine stores none.

What it needs:

- The **AWS CLI** (`aws`, version 2) and the **Session Manager plugin**
  (`session-manager-plugin`). If one is missing, the form says which and where
  to get it, and connecting fails with the same message.
- The permission **`ssm:StartSession`** on the managed node and on the
  document (`arn:aws:ssm:<region>::document/AWS-StartPortForwardingSession…`).
- The SSM agent running on the node (3.0.222 or later to carry several
  connections at once: every tab and the explorer open their own).

Messages that say what went wrong: a node that isn't connected to Systems
Manager, a missing permission, expired credentials (`aws sso login`), a
document AWS refused. The AWS CLI's own words follow.

## Kubernetes

Fields:

- **Context:** from the kubeconfig, listed when `kubectl` can read it. Empty:
  the current one.
- **Namespace:** listed when the cluster lets the user list them. Empty: the
  context's.
- **Target:** a **Service** (the default), a **Pod** or a **Deployment**, and
  its **name**, listed from the namespace when the cluster allows it. Any name
  can also be typed.
- **Remote port:** the port on the target. Empty: the port of the General
  tab (or the engine's default).

On connect DBine runs `kubectl port-forward --context=<context>
--namespace=<namespace> --address=127.0.0.1 <kind>/<name> <free local
port>:<remote port>`. The server in the General tab isn't used to reach the
database; it is the name the TLS certificate is checked against.

What it needs: `kubectl`, and the sign-in plugins the kubeconfig uses
(`aws`, `gke-gcloud-auth-plugin`, `kubelogin`…). DBine also looks for them
in the usual install folders, since an app opened from the Finder doesn't get
the shell's `PATH`.

## How it works

- DBine picks a free port on `127.0.0.1`, starts the tool on it and waits
  until the tool says the port is open (`Port … opened for sessionId …`,
  `Forwarding from 127.0.0.1:… -> …`), for up to 45 seconds. If the tool ends
  first, its message is shown; if the port was taken in between, it retries
  once on another port.
- **One forward per connection:** all of the connection's sessions use it. It
  starts the first time it's needed.
- **If the process ends** (the SSM session timed out, the pod was deleted,
  `kubectl` lost the pod), the sessions using it fail like with a dropped SSH
  tunnel, and the next connection starts a new forward.
- **It stops** when disconnecting, editing or deleting the connection, and
  when DBine quits: DBine stops the process by its own PID, together with
  what it started (the Session Manager plugin), first politely and then for
  good.
- **If DBine crashes** and can't stop them, the forwards would keep a local
  port open into the network. So each running forward is on record in DBine's
  data folder (`forwards/`, one small file each: its PID and process group,
  its start time, the exact program and arguments), removed when its process
  ends. At the next start of DBine or of the `dbine` CLI, the record of a
  DBine that's no longer running is checked: the process group is stopped
  only if that PID is still the same process (same start time, and the same
  program and arguments; on Windows the same program file), so a PID the
  system gave to another program is never touched. The record goes either
  way.
- Nothing secret goes on the command line or into the state file. The
  settings are the connection's options `ssm.*` and `k8s.*`; they sync and
  export with the connection, and versions without this feature ignore them
  (the connection then connects directly).

## Particularities

- **The local port** is opened by the tool, so it is reachable from other
  processes on the same computer, as when running the tool by hand. The SSH
  tunnel's local port, which DBine opens itself, only accepts the user's own
  processes.
- **TLS:** as with the SSH tunnel, the driver connects to `127.0.0.1`, and the
  certificate is checked against the server in the General tab.
- **Flathub version:** the Flatpak sandbox can't run the system's `aws` or
  `kubectl`; use the version from dbine.com.
- **Connection strings** copied from a connection that uses a forward point
  at the server, with a note that another computer needs the same forward.
- **Importing connections** from other tools doesn't bring AWS SSM or
  Kubernetes settings: none of the formats DBine imports carries them.
