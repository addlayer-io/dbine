# Backups

Right-click a database › **Backups…** opens a tab with everything about that
database's backups: the history, making a new one and restoring. On engines
whose backups cover the whole server (Redis, Elasticsearch snapshots, Weaviate…), the
option is also in the connection's menu.

The tab has two parts.

## DBine copies

They work for **all engines**. A copy is a script with the database's
structure and, if requested, its data, saved to a local file.

- **New copy:** you choose the file and whether it includes the data. By
  default it goes to `Documents/DBine/Backups/<connection>/<database>-<date>.sql`.
  - The script drops and recreates each object (`DROP … IF EXISTS` and
    `CREATE`). The data follows (`INSERT` in batches, in the engine's
    syntax) and, at the end, the indexes and foreign keys.
  - It is the same as **Generate script…** with all objects checked.
  - Progress is shown and it can be cancelled. If it is cancelled or fails,
    the half-written file is deleted.
- **History:** date, whether it has data, number of objects and rows, size and
  file path. It stays in this machine's local state: it doesn't travel with
  sync.
- **Restore:** runs the script on the chosen database, which can be the same
  or another. It is the same as **Run file…**.
  - It asks for confirmation, because it replaces the copy's objects that
    already exist in that database.
  - You can continue even if a statement fails; errors are shown at the end.
- **Delete:** removes the copy from the list and, if chosen, also deletes the
  file.

## Server backups

These are made by the engine itself (`BACKUP DATABASE` in SQL Server,
`BACKUP … TO Disk(…)` in ClickHouse, Elasticsearch, Qdrant and Milvus 3.0 snapshots, Weaviate's
backup modules, Chroma Cloud forks, the backups and collections of a Pinecone project, the tags
on a LanceDB table's versions, the file copies of Faiss…),
where they exist (HelixDB has none: its API has no backup call, so its storage is copied
with the server stopped or with the storage provider's snapshots; Ahnlich has none: it saves its data to a file when started
with `--enable-persistence`, and a backup is a copy of that file):

- **History:** what the server has on record (date, type, database, size,
  location and status), on engines that report it.
- **Back up, Restore and Delete:** each engine asks for its options (type,
  destination, compression, repository…). With those options DBine builds the
  **script in the engine's language**, shows it and runs it only on clicking
  **Run**. The script can be copied to run elsewhere.
- The files stay where the server leaves them, not on this machine. The tab
  says what each engine needs (for example, a configured backup disk in
  ClickHouse, a registered repository in Elasticsearch, or a backup module
  enabled on the server in Weaviate).
- These scripts aren't saved in the query history.

**Milvus** backs up with snapshots, which arrived in Milvus 3.0. A snapshot is
of one collection, stays in the server's object storage until it is deleted
and is restored into a new collection (a job the Jobs window shows). On Milvus
2.x the tab says snapshots don't exist and points to the separate
`milvus-backup` tool.

**Read-only** connections show the history, but don't offer making backups or
restoring.

What each engine supports is in
[`engine-support.md`](engine-support.md#backups).

### Pinecone

Pinecone's backups are of an index, never of a namespace, so the tab opens
from the connection. There are two kinds:

- A **serverless index's backup**: create, list (the whole project's) and delete. **Restore** always creates a new index from the backup
  (`POST /backups/<id>/create-index`); Pinecone runs it as a restore job, which
  is listed in the server jobs.
- A **pod index's collection**: the pods' static copy. Restoring creates a new
  pod index from it.

A backup can't be downloaded: Pinecone keeps it. Weekly backup schedules are
server jobs, and the health check offers one as the fix for a serverless index
without a backup. See
[`engine-support.md`](engine-support.md#backups).

## Contract

- `Driver::backup()` says what the engine offers (`BackupSpec`): the options
  of a backup and of a restore, and whether it can restore, delete and list
  the history. It also says whether backups cover the whole server, which
  database the scripts run on and a note for the tab. `None`: only DBine
  copies.
- `Session::backups(database)` reads the server's history.
- `Driver::backup_script(action)` writes the script of a backup, a restore or
  a delete.

DBine copies don't go through the driver: they use script generation
(`generate_script`) and file execution (`run_script_file`).
