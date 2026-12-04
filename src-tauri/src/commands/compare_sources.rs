//! The sides of "Comparar esquemas" besides a live database: a schema
//! snapshot (`*.dbine-schema.json`), a scripts folder the generator wrote
//! (recognized by its `model.dbine-schema.json`), or either of them at a git
//! revision of a project. Also where snapshots are saved.
//!
//! A side loads into the same [`DbModel`] the comparison already takes, plus
//! where it came from ([`SideOrigin`], for the view and the report) and its
//! warnings: what the snapshot couldn't read when it was taken, and the
//! folder's scripts that were edited by hand or are missing since.
//!
//! Snapshot and folder files are untrusted input: their size is capped
//! before they're read, the snapshot is validated strictly
//! ([`dbine_schema::snapshot`]), and a folder's listed paths can't leave it.

use crate::commands::compare::{self, LoadArgs};
use crate::commands::projects_git::{blob_at, blob_within, resolve_rev, Blob};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::StateStore;
use dbine_schema::compare::DbModel;
use dbine_schema::scope::{Pick, Scope};
use dbine_schema::snapshot::{
    FileEntry, Snapshot, SnapshotError, EXTENSION, FOLDER_MODEL, MAX_BYTES,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use tauri::State;

impl From<SnapshotError> for CommandError {
    fn from(e: SnapshotError) -> Self {
        CommandError::BadRequest(e.to_string())
    }
}

/// What one side of a comparison reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SideSpec {
    Live {
        connection_id: String,
        #[serde(default)]
        database: String,
        #[serde(default)]
        schemas: Vec<String>,
    },
    Snapshot {
        path: String,
    },
    Folder {
        path: String,
    },
    /// A snapshot, or a scripts folder's `model.dbine-schema.json`, at a
    /// revision of a project: a commit hash, a branch, a tag or `HEAD`
    /// (`""` is `HEAD`).
    Git {
        project_id: String,
        #[serde(default)]
        rev: String,
        path: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideKind {
    Live,
    Snapshot,
    Folder,
    Git,
}

/// Where a side came from, for the view's header and the report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SideOrigin {
    pub kind: SideKind,
    pub label: String,
    pub driver: String,
    pub database: String,
    #[serde(default)]
    pub path: Option<String>,
    /// A git side's full commit hash.
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub taken_at: Option<String>,
    #[serde(default)]
    pub app_version: Option<String>,
    #[serde(default)]
    pub engine_version: Option<String>,
    /// Read from (or taken from) one of the company's connections.
    #[serde(default)]
    pub managed: bool,
}

#[derive(Debug, Serialize)]
pub struct SideLoaded {
    #[serde(flatten)]
    pub model: DbModel,
    pub warnings: Vec<String>,
    pub origin: SideOrigin,
}

#[derive(Deserialize)]
pub struct LoadSideArgs {
    pub side: SideSpec,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn schema_compare_load_side(
    state: State<'_, AppState>,
    args: LoadSideArgs,
) -> CommandResult<SideLoaded> {
    load_side(&state, &args.side).await
}

const NOT_A_FOLDER: &str =
    "la carpeta no tiene model.dbine-schema.json: solo se comparan carpetas de scripts generadas por DBine";

pub(crate) async fn load_side(state: &AppState, side: &SideSpec) -> CommandResult<SideLoaded> {
    match side {
        SideSpec::Live {
            connection_id,
            database,
            schemas,
        } => {
            let conn = state
                .store
                .get_connection(connection_id)?
                .ok_or_else(|| CommandError::NotFound("conexión inexistente".into()))?;
            let loaded = compare::load_model(
                state,
                LoadArgs {
                    connection_id: connection_id.clone(),
                    database: database.clone(),
                    schemas: schemas.clone(),
                },
            )
            .await?;
            let label = if database.is_empty() {
                conn.name.clone()
            } else {
                format!("{} / {database}", conn.name)
            };
            Ok(SideLoaded {
                origin: SideOrigin {
                    kind: SideKind::Live,
                    label,
                    driver: loaded.model.driver.clone(),
                    database: database.clone(),
                    path: None,
                    commit: None,
                    taken_at: None,
                    app_version: None,
                    engine_version: loaded.engine_version,
                    managed: state.store.is_managed_connection(connection_id)?,
                },
                model: loaded.model,
                warnings: loaded.warnings,
            })
        }
        SideSpec::Snapshot { path } => {
            let file = PathBuf::from(path);
            let read = file.clone();
            let (snap, files) = blocking(move || {
                let snap = Snapshot::read(&read)?;
                let dir = read.parent().map(Path::to_path_buf).unwrap_or_default();
                let files = read_listed(&dir, &snap.files, MAX_SIDE_BYTES)?;
                Ok((snap, files))
            })
            .await?;
            let label = file_label(&file);
            Ok(from_snapshot(
                snap,
                &files,
                SideKind::Snapshot,
                label,
                path.clone(),
                None,
            ))
        }
        SideSpec::Folder { path } => {
            let dir = PathBuf::from(path);
            let read = dir.clone();
            let (snap, files) = blocking(move || {
                let model = read.join(FOLDER_MODEL);
                if !model.is_file() {
                    return Err(CommandError::BadRequest(NOT_A_FOLDER.into()));
                }
                let snap = Snapshot::read(&model)?;
                let files = read_listed(&read, &snap.files, MAX_SIDE_BYTES)?;
                Ok((snap, files))
            })
            .await?;
            let label = file_label(&dir);
            Ok(from_snapshot(
                snap,
                &files,
                SideKind::Folder,
                label,
                path.clone(),
                None,
            ))
        }
        SideSpec::Git {
            project_id,
            rev,
            path,
        } => load_git_side(&state.store, project_id, rev, path).await,
    }
}

/// A snapshot, or a scripts folder's model, at a revision of a project. A
/// folder's scripts are read at the same commit and checked against the
/// model. The origin records the full commit hash.
pub(crate) async fn load_git_side(
    store: &StateStore,
    project_id: &str,
    rev: &str,
    path: &str,
) -> CommandResult<SideLoaded> {
    load_git_side_within(store, project_id, rev, path, MAX_SIDE_BYTES).await
}

/// [`load_git_side`], its scripts read up to `budget` bytes in all: each one
/// is hashed and dropped, never kept.
pub(crate) async fn load_git_side_within(
    store: &StateStore,
    project_id: &str,
    rev: &str,
    path: &str,
    budget: u64,
) -> CommandResult<SideLoaded> {
    let path = path.trim().replace('\\', "/");
    if !path.to_lowercase().ends_with(EXTENSION) {
        return Err(CommandError::BadRequest(
            "la ruta tiene que ser un snapshot (.dbine-schema.json) o el model.dbine-schema.json de una carpeta de scripts".into(),
        ));
    }
    let rev = match rev.trim() {
        "" => "HEAD",
        r => r,
    };
    let commit = resolve_rev(store, project_id, rev).await?;
    let short = commit[..7].to_string();
    let bytes = blob_at(store, project_id, &commit, &path, MAX_BYTES)
        .await?
        .ok_or_else(|| {
            CommandError::BadRequest(format!("«{path}» no está en la revisión {short}"))
        })?;
    let snap = blocking(move || Ok(Snapshot::from_slice(&bytes)?)).await?;
    // The folder's scripts sit next to its model, at the same commit.
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    let mut files = HashMap::new();
    let mut left = budget;
    for f in &snap.files {
        let at = if dir.is_empty() {
            f.path.clone()
        } else {
            format!("{dir}/{}", f.path)
        };
        // Above what's left of the side's budget it isn't read: the side
        // is refused. One blob at a time is in memory, then only its digest.
        let digest = match blob_within(store, project_id, &commit, &at, left).await {
            Ok(Blob::Bytes(bytes)) => {
                left = left.saturating_sub(bytes.len() as u64);
                Some(content_hash(&bytes))
            }
            Ok(Blob::TooLarge) => return Err(SnapshotError::TooLarge.into()),
            Ok(Blob::Missing) | Err(_) => None,
        };
        files.insert(f.path.clone(), digest);
    }
    let name = crate::commands::projects::get(store, project_id)?.name;
    let label = format!("{name}@{short}:{path}");
    Ok(from_snapshot(
        snap,
        &files,
        SideKind::Git,
        label,
        path.clone(),
        Some(commit),
    ))
}

/// File I/O and parsing off the async workers (a snapshot may be large).
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CommandError::Internal(e.to_string()))?
}

fn file_label(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

/// A loaded snapshot as a side: its model with its scope, the integrity
/// warnings of its files, then what it couldn't read when it was taken.
pub(crate) fn from_snapshot(
    snap: Snapshot,
    files: &HashMap<String, Option<String>>,
    kind: SideKind,
    label: String,
    path: String,
    commit: Option<String>,
) -> SideLoaded {
    let mut warnings = integrity_warnings(&snap.files, files);
    warnings.extend(snap.warnings.iter().cloned());
    let origin = SideOrigin {
        kind,
        label,
        driver: snap.driver.clone(),
        database: snap.database.clone(),
        path: Some(path),
        commit,
        taken_at: Some(snap.taken_at.clone()),
        app_version: Some(snap.app_version.clone()),
        engine_version: snap.engine_version.clone(),
        managed: snap.managed,
    };
    SideLoaded {
        model: snap.into_model(),
        warnings,
        origin,
    }
}

/// The most a side's listed scripts are read, in all.
pub(crate) const MAX_SIDE_BYTES: u64 = MAX_BYTES;

/// Each listed file's content hash under `dir` (`None`: missing, not a
/// regular file, or a link that leads out of `dir`). The paths were
/// validated with the snapshot (relative, no `..`). Each file is hashed as
/// it's read and only its digest kept; past `budget` bytes in all, the side
/// is refused.
fn read_listed(
    dir: &Path,
    files: &[FileEntry],
    budget: u64,
) -> Result<HashMap<String, Option<String>>, SnapshotError> {
    let root = dir.canonicalize().ok();
    let mut left = budget;
    let mut out = HashMap::new();
    for f in files {
        let p = dir.join(&f.path);
        let inside = match (&root, p.canonicalize()) {
            (Some(root), Ok(real)) => real.starts_with(root),
            _ => false,
        };
        let digest = if inside && std::fs::metadata(&p).is_ok_and(|m| m.is_file()) {
            match std::fs::File::open(&p) {
                Ok(file) => hash_reader(file, &mut left)?,
                Err(_) => None,
            }
        } else {
            None
        };
        out.insert(f.path.clone(), digest);
    }
    Ok(out)
}

/// A script's content hash ([`content_hash`]), computed as it's read: at
/// most `*budget` bytes are read (and taken from it); past that, `TooLarge`.
/// `None` when it can't be read.
pub(crate) fn hash_reader(r: impl Read, budget: &mut u64) -> Result<Option<String>, SnapshotError> {
    let mut h = ContentHasher::default();
    let mut r = r.take(budget.saturating_add(1));
    let mut buf = vec![0u8; 64 * 1024];
    let mut read = 0u64;
    loop {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                read += n as u64;
                if read > *budget {
                    return Err(SnapshotError::TooLarge);
                }
                h.update(&buf[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(None),
        }
    }
    *budget -= read;
    Ok(Some(h.finish()))
}

/// SHA-256 of a script fed in pieces: a UTF-8 BOM at the very start is
/// dropped and CRLF counts as LF, also when a piece ends between the two.
#[derive(Default)]
struct ContentHasher {
    h: Sha256,
    /// The first bytes, until it's known whether they're a BOM.
    head: Vec<u8>,
    started: bool,
    /// The last piece ended in `\r`.
    cr: bool,
}

impl ContentHasher {
    fn update(&mut self, mut bytes: &[u8]) {
        if !self.started {
            let need = 3 - self.head.len();
            let take = need.min(bytes.len());
            self.head.extend_from_slice(&bytes[..take]);
            bytes = &bytes[take..];
            if self.head.len() < 3 {
                return;
            }
            self.start();
        }
        self.feed(bytes);
    }

    fn start(&mut self) {
        self.started = true;
        let head = std::mem::take(&mut self.head);
        let rest = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&head).to_vec();
        self.feed(&rest);
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.cr {
            self.cr = false;
            if bytes[0] == b'\n' {
                self.h.update(b"\n");
                bytes = &bytes[1..];
            } else {
                self.h.update(b"\r");
            }
        }
        while let Some(i) = bytes.windows(2).position(|w| w == b"\r\n") {
            self.h.update(&bytes[..i]);
            self.h.update(b"\n");
            bytes = &bytes[i + 2..];
        }
        if let Some(stripped) = bytes.strip_suffix(b"\r") {
            self.h.update(stripped);
            self.cr = true;
        } else {
            self.h.update(bytes);
        }
    }

    fn finish(mut self) -> String {
        if !self.started {
            self.start();
        }
        if self.cr {
            self.h.update(b"\r");
        }
        self.h
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

/// SHA-256 (lowercase hex) of a script's content with a UTF-8 BOM stripped
/// and CRLF turned into LF: a checkout with `core.autocrlf` or an editor
/// that adds a BOM isn't an edit.
pub(crate) fn content_hash(bytes: &[u8]) -> String {
    let mut h = ContentHasher::default();
    h.update(bytes);
    h.finish()
}

/// The listed files that were edited by hand or are missing, in run order.
/// `digests`: each listed path's content hash (`None` = missing).
pub(crate) fn integrity_warnings(
    files: &[FileEntry],
    digests: &HashMap<String, Option<String>>,
) -> Vec<String> {
    let mut files: Vec<&FileEntry> = files.iter().collect();
    files.sort_by_key(|f| f.order);
    files
        .into_iter()
        .filter_map(|f| match digests.get(&f.path) {
            Some(Some(digest)) if *digest == f.sha256 => None,
            Some(Some(_)) => Some(format!(
                "{}: editado a mano, no se refleja en la comparación",
                f.path
            )),
            _ => Some(format!("{}: falta en la carpeta", f.path)),
        })
        .collect()
}

// -- saving a snapshot --------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum SnapshotSource {
    /// A database, read now.
    Live {
        connection_id: String,
        #[serde(default)]
        database: String,
        #[serde(default)]
        schemas: Vec<String>,
    },
    /// A model already loaded (a side of the Compare view, a diagram).
    Model {
        model: DbModel,
        #[serde(default)]
        database: String,
        #[serde(default)]
        engine_version: Option<String>,
        #[serde(default)]
        scope: Option<Scope>,
        #[serde(default)]
        managed: bool,
    },
}

#[derive(Deserialize)]
pub struct SnapshotSaveArgs {
    pub path: String,
    pub source: SnapshotSource,
}

#[derive(Debug, Serialize)]
pub struct SnapshotSaved {
    pub path: String,
    pub tables: usize,
    pub objects: usize,
    pub warnings: Vec<String>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn schema_snapshot_save(
    state: State<'_, AppState>,
    args: SnapshotSaveArgs,
) -> CommandResult<SnapshotSaved> {
    save_snapshot(&state, args).await
}

/// `path` with the snapshot extension, added when it lacks it.
fn with_snapshot_extension(path: &str) -> String {
    if path.to_lowercase().ends_with(EXTENSION) {
        path.to_string()
    } else {
        format!("{path}{EXTENSION}")
    }
}

pub(crate) async fn save_snapshot(
    state: &AppState,
    args: SnapshotSaveArgs,
) -> CommandResult<SnapshotSaved> {
    if args.path.trim().is_empty() {
        return Err(CommandError::BadRequest(
            "falta dónde guardar el snapshot".into(),
        ));
    }
    let path = with_snapshot_extension(&args.path);
    let taken_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let app_version = env!("CARGO_PKG_VERSION");
    let snap = match args.source {
        SnapshotSource::Live {
            connection_id,
            database,
            schemas,
        } => {
            let loaded = compare::load_model(
                state,
                LoadArgs {
                    connection_id: connection_id.clone(),
                    database: database.clone(),
                    schemas: schemas.clone(),
                },
            )
            .await?;
            let mut s = Snapshot::new(loaded.model, database, taken_at, app_version);
            s.engine_version = loaded.engine_version;
            s.scope = if schemas.is_empty() {
                Scope::all()
            } else {
                Scope {
                    schemas: Pick::Only(schemas.clone()),
                    kinds: Pick::All,
                    objects: Pick::All,
                }
            };
            s.schemas = schemas;
            s.managed = state.store.is_managed_connection(&connection_id)?;
            s.warnings = loaded.warnings;
            s
        }
        SnapshotSource::Model {
            mut model,
            database,
            engine_version,
            scope,
            managed,
        } => {
            model.scope = None;
            let scope = scope.unwrap_or_else(Scope::all);
            let mut s = Snapshot::new(model, database, taken_at, app_version);
            s.engine_version = engine_version;
            s.schemas = match &scope.schemas {
                Pick::Only(v) => v.clone(),
                Pick::All => Vec::new(),
            };
            s.scope = scope;
            s.managed = managed;
            s
        }
    };
    let saved = SnapshotSaved {
        path: path.clone(),
        tables: snap.model.tables.len(),
        objects: snap.model.objects.len(),
        warnings: snap.warnings.clone(),
    };
    blocking(move || {
        let json = snap.to_json();
        // What's written must read back: a model handed in by the UI is
        // checked like any snapshot file.
        Snapshot::from_slice(json.as_bytes())?;
        write_atomic(Path::new(&path), &json)
    })
    .await?;
    Ok(saved)
}

/// Writes `text` to `<path>.tmp-<pid>` and renames it into place, so a
/// failure never leaves half a file where the old one was.
pub(crate) fn write_atomic(path: &Path, text: &str) -> CommandResult<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let fail = |e: std::io::Error| {
        CommandError::Internal(format!("no se pudo guardar «{}»: {e}", path.display()))
    };
    // Never through a link at the temporary name.
    if let Err(e) = crate::commands::scripts::write_new(&tmp, text.as_bytes()) {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(e));
    }
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        fail(e)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_core::{SavedConnection, StateStore};
    use dbine_driver::ConnectionConfig;
    use dbine_schema::compare::{CompareOptions, Status};
    use dbine_schema::snapshot::FileEntry;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dbine-p07-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Removes the folder when the test ends, also on a failed assertion.
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn save(state: &AppState, id: &str, name: &str, config: ConnectionConfig) {
        state
            .store
            .save_connection(&SavedConnection {
                id: id.into(),
                name: name.into(),
                color: None,
                config,
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
    }

    /// A SQLite file with keys, an index, a check, a view, a trigger and a
    /// row, saved as connection "s" ("tienda"), whose config carries a
    /// password.
    fn shop() -> (AppState, PathBuf, Cleanup) {
        let dir = temp("shop");
        let file = dir.join("shop.sqlite");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(
                "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT UNIQUE, CHECK (length(name) > 0));
                 CREATE TABLE \"orders<x>\" (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id) ON DELETE CASCADE, total REAL DEFAULT 0);
                 CREATE INDEX ix_orders_customer ON \"orders<x>\" (customer_id);
                 CREATE VIEW big_customers AS SELECT c.name FROM customers c JOIN \"orders<x>\" o ON o.customer_id = c.id WHERE o.total > 100;
                 CREATE TRIGGER trg_customers AFTER INSERT ON customers BEGIN SELECT 1; END;
                 INSERT INTO customers (name, email) VALUES ('ZZ-row-value', 'x@y');",
            )
            .unwrap();
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        save(
            &state,
            "s",
            "tienda",
            ConnectionConfig {
                driver: "sqlite".into(),
                host: file.to_string_lossy().into_owned(),
                password: Some("pw-secret-123".into()),
                ..Default::default()
            },
        );
        (state, dir.clone(), Cleanup(dir))
    }

    fn all_equal(left: &DbModel, right: &DbModel) {
        let r = dbine_schema::compare::compare(left, right, &CompareOptions::default());
        assert!(
            r.tables.iter().all(|t| t.status == Status::Equal)
                && r.objects.iter().all(|o| o.status == Status::Equal),
            "{r:#?}"
        );
    }

    #[tokio::test]
    async fn a_snapshot_reads_back_as_its_database() {
        let (state, dir, _clean) = shop();
        let saved = save_snapshot(
            &state,
            SnapshotSaveArgs {
                path: dir.join("tienda").to_string_lossy().into(),
                source: SnapshotSource::Live {
                    connection_id: "s".into(),
                    database: "main".into(),
                    schemas: vec![],
                },
            },
        )
        .await
        .unwrap();
        assert!(saved.path.ends_with("tienda.dbine-schema.json"));
        assert_eq!((saved.tables, saved.objects), (2, 2));
        let text = std::fs::read_to_string(&saved.path).unwrap();
        assert!(
            !text.contains("ZZ-row-value") && !text.contains("pw-secret-123"),
            "schema only"
        );
        let snap = load_side(
            &state,
            &SideSpec::Snapshot {
                path: saved.path.clone(),
            },
        )
        .await
        .unwrap();
        let live = load_side(
            &state,
            &SideSpec::Live {
                connection_id: "s".into(),
                database: "main".into(),
                schemas: vec![],
            },
        )
        .await
        .unwrap();
        all_equal(&snap.model, &live.model);
        assert_eq!(
            (snap.origin.kind, snap.origin.label.as_str()),
            (SideKind::Snapshot, "tienda.dbine-schema.json")
        );
        assert!(snap.origin.taken_at.is_some() && snap.model.scope == Some(Scope::all()));
        assert_eq!(
            (live.origin.kind, live.origin.label.as_str()),
            (SideKind::Live, "tienda / main")
        );
        assert!(live.origin.engine_version.is_some());
        // A model with a scope (a diagram's: tables only).
        let only_tables = Scope {
            schemas: Pick::All,
            kinds: Pick::Only(vec!["table".into()]),
            objects: Pick::All,
        };
        let p = save_snapshot(
            &state,
            SnapshotSaveArgs {
                path: dir.join("t.dbine-schema.json").to_string_lossy().into(),
                source: SnapshotSource::Model {
                    model: live.model.clone(),
                    database: "main".into(),
                    engine_version: None,
                    scope: Some(only_tables.clone()),
                    managed: false,
                },
            },
        )
        .await
        .unwrap();
        assert!(p.path.ends_with("/t.dbine-schema.json"), "{}", p.path);
        let side = load_side(&state, &SideSpec::Snapshot { path: p.path })
            .await
            .unwrap();
        assert_eq!(side.model.scope, Some(only_tables));
        let r =
            dbine_schema::compare::compare(&side.model, &live.model, &CompareOptions::default());
        assert!(
            r.objects.is_empty(),
            "the view and trigger are outside the scope"
        );
        assert!(r.tables.iter().all(|t| t.status == Status::Equal));
        // A model the UI hands in is checked like a file.
        let mut bad = live.model.clone();
        bad.driver = "No Such".into();
        assert!(save_snapshot(
            &state,
            SnapshotSaveArgs {
                path: dir.join("bad").to_string_lossy().into(),
                source: SnapshotSource::Model {
                    model: bad,
                    database: "main".into(),
                    engine_version: None,
                    scope: None,
                    managed: false,
                },
            },
        )
        .await
        .is_err());
        assert!(!dir.join("bad.dbine-schema.json").exists());
    }

    #[test]
    fn content_hash_ignores_line_endings_and_bom() {
        assert_eq!(
            content_hash(b"a\n"),
            "87428fc522803d31065e7bce3cf03fe475096631e5e07bbd7a0fde60c4cf25c7"
        );
        assert_eq!(content_hash(b"a\r\n"), content_hash(b"a\n"));
        assert_eq!(content_hash(b"\xEF\xBB\xBFa\r\n"), content_hash(b"a\n"));
        assert_ne!(content_hash(b"a\n"), content_hash(b"a"));
        assert_ne!(
            content_hash(b"a\r"),
            content_hash(b"a\n"),
            "a lone CR stays"
        );
    }

    /// A reader that gives one byte at a time: every split a stream can make.
    struct Drip<'a>(&'a [u8]);
    impl Read for Drip<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.split_first() {
                Some((b, rest)) if !buf.is_empty() => {
                    buf[0] = *b;
                    self.0 = rest;
                    Ok(1)
                }
                _ => Ok(0),
            }
        }
    }

    #[test]
    fn streamed_hash_is_the_content_hash() {
        for text in [
            &b""[..],
            b"\xEF\xBB",
            b"\xEF\xBB\xBF",
            b"\xEF\xBB\xBFa\r\nb\r\r\nc\r",
            b"a\r\n\r\n",
            b"x\xEF\xBB\xBFy",
        ] {
            let mut budget = 100;
            assert_eq!(
                hash_reader(Drip(text), &mut budget).unwrap().as_deref(),
                Some(content_hash(text).as_str()),
                "{text:?}"
            );
            assert_eq!(budget, 100 - text.len() as u64, "what was read is taken");
        }
        assert_eq!(content_hash(b"\xEF\xBB\xBFa\r\n"), content_hash(b"a\n"));
        // Past the budget: refused, after reading one byte more at most.
        let mut budget = 4;
        assert_eq!(
            hash_reader(std::io::repeat(b'x'), &mut budget),
            Err(SnapshotError::TooLarge)
        );
    }

    /// A folder whose model lists files (`name`, content) and links.
    fn listed(dir: &Path, files: &[(&str, &[u8])]) -> Vec<FileEntry> {
        files
            .iter()
            .enumerate()
            .map(|(i, (name, text))| {
                std::fs::write(dir.join(name), text).unwrap();
                FileEntry {
                    path: name.to_string(),
                    sha256: content_hash(text),
                    order: i as u32 + 1,
                    object: None,
                }
            })
            .collect()
    }

    #[test]
    fn folder_reads_are_capped_in_all() {
        let dir = temp("cap");
        let _clean = Cleanup(dir.clone());
        let files = listed(
            &dir,
            &[
                ("a.sql", &[b'a'; 100]),
                ("b.sql", &[b'b'; 100]),
                ("c.sql", &[b'c'; 100]),
            ],
        );
        assert_eq!(read_listed(&dir, &files, 250), Err(SnapshotError::TooLarge));
        let ok = read_listed(&dir, &files, 300).unwrap();
        assert!(integrity_warnings(&files, &ok).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn folder_reads_dont_follow_links_out() {
        let dir = temp("links");
        let outside = temp("outside");
        let _clean = (Cleanup(dir.clone()), Cleanup(outside.clone()));
        std::fs::write(outside.join("secret.sql"), "select 1;\n").unwrap();
        let mut files = listed(&dir, &[("inner.sql", b"select 2;\n")]);
        std::os::unix::fs::symlink(outside.join("secret.sql"), dir.join("a.sql")).unwrap();
        std::os::unix::fs::symlink(dir.join("inner.sql"), dir.join("b.sql")).unwrap();
        for (name, text) in [("a.sql", &b"select 1;\n"[..]), ("b.sql", b"select 2;\n")] {
            files.push(FileEntry {
                path: name.into(),
                sha256: content_hash(text),
                order: files.len() as u32 + 1,
                object: None,
            });
        }
        let read = read_listed(&dir, &files, MAX_SIDE_BYTES).unwrap();
        assert_eq!(read["a.sql"], None, "a link out of the folder isn't read");
        assert!(read["b.sql"].is_some(), "a link inside it is");
        assert_eq!(
            integrity_warnings(&files, &read),
            ["a.sql: falta en la carpeta"]
        );
    }

    /// A folder with public/table/a.sql and public/table/b.sql, and its model.
    fn folder_fixture() -> (AppState, PathBuf, Cleanup) {
        let dir = temp("folder");
        std::fs::create_dir_all(dir.join("public/table")).unwrap();
        std::fs::write(dir.join("public/table/a.sql"), "select 1;\n").unwrap();
        std::fs::write(dir.join("public/table/b.sql"), "select 2;\n").unwrap();
        let model = DbModel {
            driver: "postgres".into(),
            tables: vec![],
            objects: vec![],
            scope: None,
        };
        let mut snap = Snapshot::new(model, "ventas", "2026-12-03T10:00:00Z", "1.9.0");
        snap.files = vec![
            FileEntry {
                path: "public/table/a.sql".into(),
                sha256: content_hash(b"select 1;\n"),
                order: 1,
                object: None,
            },
            FileEntry {
                path: "public/table/b.sql".into(),
                sha256: content_hash(b"select 2;\n"),
                order: 2,
                object: None,
            },
        ];
        std::fs::write(dir.join(FOLDER_MODEL), snap.to_json()).unwrap();
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        (state, dir.clone(), Cleanup(dir))
    }

    #[tokio::test]
    async fn folder_side_checks_its_files() {
        let (state, dir, _clean) = folder_fixture();
        let spec = SideSpec::Folder {
            path: dir.to_string_lossy().into(),
        };
        let side = || load_side(&state, &spec);
        let first = side().await.unwrap();
        assert!(first.warnings.is_empty(), "{:?}", first.warnings);
        assert_eq!(first.origin.kind, SideKind::Folder);
        assert!(first.origin.label.starts_with("dbine-p07-folder-"));
        std::fs::write(dir.join("public/table/a.sql"), b"\xEF\xBB\xBFselect 1;\r\n").unwrap();
        assert!(
            side().await.unwrap().warnings.is_empty(),
            "CRLF and BOM aren't edits"
        );
        std::fs::write(dir.join("public/table/a.sql"), "select 2;\n").unwrap();
        std::fs::remove_file(dir.join("public/table/b.sql")).unwrap();
        assert_eq!(
            side().await.unwrap().warnings,
            [
                "public/table/a.sql: editado a mano, no se refleja en la comparación",
                "public/table/b.sql: falta en la carpeta"
            ]
        );
        // A folder in place of a file counts as missing.
        std::fs::create_dir_all(dir.join("public/table/b.sql")).unwrap();
        assert_eq!(side().await.unwrap().warnings.len(), 2);
        // The model file itself, as a snapshot side, checks the same files.
        let as_file = load_side(
            &state,
            &SideSpec::Snapshot {
                path: dir.join(FOLDER_MODEL).to_string_lossy().into(),
            },
        )
        .await
        .unwrap();
        assert_eq!(as_file.warnings.len(), 2);
        let empty = dir.join("vacia");
        std::fs::create_dir_all(&empty).unwrap();
        let e = load_side(
            &state,
            &SideSpec::Folder {
                path: empty.to_string_lossy().into(),
            },
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("model.dbine-schema.json"));
        // Not a snapshot at all.
        std::fs::write(empty.join("x.dbine-schema.json"), "{}").unwrap();
        let e = load_side(
            &state,
            &SideSpec::Snapshot {
                path: empty.join("x.dbine-schema.json").to_string_lossy().into(),
            },
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("no es un snapshot"), "{e}");
    }

    #[test]
    fn company_snapshots_keep_the_ai_rule() {
        use crate::enterprise::{ai_refused_for_files, refuse_ai_for_company_snapshot};
        assert!(refuse_ai_for_company_snapshot(false, false).is_ok());
        assert!(
            refuse_ai_for_company_snapshot(true, false).is_err(),
            "no Enterprise session allows it here"
        );
        // (signed in, allows the AI)
        let forbids = Some((true, false));
        let allows = Some((true, true));
        assert!(ai_refused_for_files(true, true, None), "marked, no session");
        assert!(!ai_refused_for_files(true, true, allows), "marked, allowed");
        // Fail closed: a file whose "managed" was deleted is still the
        // company's while a signed-in profile forbids the AI.
        assert!(ai_refused_for_files(false, true, forbids));
        assert!(!ai_refused_for_files(false, true, allows));
        assert!(!ai_refused_for_files(false, true, None), "no profile here");
        assert!(
            !ai_refused_for_files(false, true, Some((false, false))),
            "signed out: no profile's rule"
        );
        assert!(
            !ai_refused_for_files(false, false, forbids),
            "live sides: their own rule"
        );
    }

    #[test]
    fn sides_read_their_json() {
        let git: SideSpec = serde_json::from_value(serde_json::json!(
            {"type": "git", "project_id": "p", "path": "a.dbine-schema.json"}
        ))
        .unwrap();
        assert_eq!(
            git,
            SideSpec::Git {
                project_id: "p".into(),
                rev: String::new(),
                path: "a.dbine-schema.json".into()
            }
        );
        let live: SideSpec = serde_json::from_value(serde_json::json!(
            {"type": "live", "connection_id": "c1", "database": "ventas", "schemas": []}
        ))
        .unwrap();
        assert!(matches!(live, SideSpec::Live { ref database, .. } if database == "ventas"));
        let snap: SideSpec =
            serde_json::from_value(serde_json::json!({"type": "snapshot", "path": "/x"})).unwrap();
        assert_eq!(snap, SideSpec::Snapshot { path: "/x".into() });
        assert!(serde_json::from_value::<SideSpec>(serde_json::json!({"type": "ftp"})).is_err());
        assert_eq!(with_snapshot_extension("/a/b"), "/a/b.dbine-schema.json");
        assert_eq!(
            with_snapshot_extension("/a/b.DBINE-SCHEMA.json"),
            "/a/b.DBINE-SCHEMA.json"
        );
    }

    // -- live round trips (`dbine-test-*` containers) -----------------------------------

    /// `user:pass@host:port` out of a URL.
    fn parse(url: &str) -> (Option<String>, Option<String>, String, u16) {
        let rest = url.split_once("://").map_or(url, |(_, r)| r);
        let rest = rest.split(['/', '?']).next().unwrap_or(rest);
        let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (user, pass) = auth
            .split_once(':')
            .map_or((auth, None), |(u, p)| (u, Some(p)));
        let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "0"));
        (
            (!user.is_empty()).then(|| user.to_string()),
            pass.map(str::to_string),
            host.to_string(),
            port.parse().unwrap_or(0),
        )
    }

    fn live_cfg(engine: &str, env: &str, default_url: &str, database: &str) -> ConnectionConfig {
        let url = std::env::var(env).unwrap_or_else(|_| default_url.to_string());
        let (username, password, host, port) = parse(&url);
        ConnectionConfig {
            driver: engine.into(),
            host,
            port,
            username,
            password,
            database: database.into(),
            trust_server_certificate: engine == "sqlserver",
            ..Default::default()
        }
    }

    async fn run_all(cfg: &ConnectionConfig, statements: &[&str], ignore_errors: bool) {
        let mut s = dbine_drivers::open_session(cfg, None)
            .await
            .unwrap_or_else(|e| panic!("connect {}: {e}", cfg.driver));
        for st in statements {
            let mut out = dbine_driver::QueryOutcome::default();
            let r = s.execute(st, 10, &mut out).await;
            if !ignore_errors {
                r.unwrap_or_else(|e| panic!("{st}: {e}"));
                if let Some(e) = out.error {
                    panic!("{st}: {e}");
                }
            }
        }
    }

    /// Drops the test's schema or database when the test ends, also on a
    /// failed assertion.
    struct DropAfter(ConnectionConfig, Vec<&'static str>);
    impl Drop for DropAfter {
        fn drop(&mut self) {
            let (cfg, statements) = (self.0.clone(), self.1.clone());
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(run_all(&cfg, &statements, true));
            })
            .join()
            .unwrap();
        }
    }

    /// Saves a live snapshot of `dbine_e2e_snap`, reads it back and checks
    /// every table and object is Equal against the database.
    async fn round_trip(cfg: ConnectionConfig, database: &str, schemas: Vec<String>) {
        let dir = temp("live");
        let _clean = Cleanup(dir.clone());
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        let password = cfg.password.clone().unwrap_or_default();
        save(&state, "live", "vivo", cfg);
        state.typed_secrets.insert(
            "live".into(),
            [("password".to_string(), password)].into_iter().collect(),
        );
        let saved = save_snapshot(
            &state,
            SnapshotSaveArgs {
                path: dir.join("vivo").to_string_lossy().into(),
                source: SnapshotSource::Live {
                    connection_id: "live".into(),
                    database: database.into(),
                    schemas: schemas.clone(),
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(saved.tables, 2, "parent and child");
        assert!(saved.objects >= 1, "the view");
        let snap = load_side(&state, &SideSpec::Snapshot { path: saved.path })
            .await
            .unwrap();
        let live = load_side(
            &state,
            &SideSpec::Live {
                connection_id: "live".into(),
                database: database.into(),
                schemas,
            },
        )
        .await
        .unwrap();
        assert_eq!(snap.model.tables.len(), 2);
        let child = snap
            .model
            .tables
            .iter()
            .find(|t| t.name == "child")
            .unwrap();
        assert!(child.indexes.len() >= 2 && !child.foreign_keys.is_empty());
        all_equal(&snap.model, &live.model);
        all_equal(&live.model, &snap.model);
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn compare_sources_live_round_trip_postgres() {
        let cfg = live_cfg(
            "postgres",
            "DBINE_TEST_POSTGRES_URL",
            "postgres://postgres:pw@localhost:25010",
            "postgres",
        );
        let drop = ["DROP SCHEMA IF EXISTS dbine_e2e_snap CASCADE"];
        run_all(&cfg, &drop, true).await;
        let _drop = DropAfter(cfg.clone(), drop.to_vec());
        run_all(
            &cfg,
            &[
                "CREATE SCHEMA dbine_e2e_snap",
                "CREATE TABLE dbine_e2e_snap.parent (id int PRIMARY KEY, code varchar(20) UNIQUE)",
                "CREATE TABLE dbine_e2e_snap.child (id int PRIMARY KEY, parent_id int REFERENCES dbine_e2e_snap.parent(id) ON DELETE CASCADE, qty int CHECK (qty > 0), note varchar(50) DEFAULT 'x')",
                "COMMENT ON COLUMN dbine_e2e_snap.child.note IS 'una nota'",
                "CREATE INDEX ix_z ON dbine_e2e_snap.child (qty)",
                "CREATE INDEX ix_a ON dbine_e2e_snap.child (parent_id, qty)",
                "CREATE VIEW dbine_e2e_snap.v_child AS SELECT c.id, p.code FROM dbine_e2e_snap.child c JOIN dbine_e2e_snap.parent p ON p.id = c.parent_id",
            ],
            false,
        )
        .await;
        round_trip(cfg, "postgres", vec!["dbine_e2e_snap".into()]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn compare_sources_live_round_trip_mysql() {
        let cfg = live_cfg(
            "mysql",
            "DBINE_TEST_MYSQL_URL",
            "mysql://root:pw@localhost:25011",
            "",
        );
        let drop = ["DROP DATABASE IF EXISTS dbine_e2e_snap"];
        run_all(&cfg, &drop, true).await;
        let _drop = DropAfter(cfg.clone(), drop.to_vec());
        run_all(
            &cfg,
            &[
                "CREATE DATABASE dbine_e2e_snap",
                "CREATE TABLE dbine_e2e_snap.parent (id int PRIMARY KEY, code varchar(20) UNIQUE)",
                "CREATE TABLE dbine_e2e_snap.child (id int PRIMARY KEY, parent_id int, qty int CHECK (qty > 0), note varchar(50) DEFAULT 'x' COMMENT 'una nota', CONSTRAINT fk_child_parent FOREIGN KEY (parent_id) REFERENCES dbine_e2e_snap.parent(id) ON DELETE CASCADE)",
                "CREATE INDEX ix_z ON dbine_e2e_snap.child (qty)",
                "CREATE INDEX ix_a ON dbine_e2e_snap.child (parent_id, qty)",
                "CREATE VIEW dbine_e2e_snap.v_child AS SELECT c.id, p.code FROM dbine_e2e_snap.child c JOIN dbine_e2e_snap.parent p ON p.id = c.parent_id",
            ],
            false,
        )
        .await;
        round_trip(cfg, "dbine_e2e_snap", vec![]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn compare_sources_live_round_trip_sqlserver() {
        let cfg = live_cfg(
            "sqlserver",
            "DBINE_TEST_SQLSERVER_URL",
            "mssql://sa:Pw_12345!@localhost:25013",
            "tempdb",
        );
        let drop = [
            "IF OBJECT_ID('dbine_e2e_snap.v_child', 'V') IS NOT NULL DROP VIEW dbine_e2e_snap.v_child",
            "IF OBJECT_ID('dbine_e2e_snap.child', 'U') IS NOT NULL DROP TABLE dbine_e2e_snap.child",
            "IF OBJECT_ID('dbine_e2e_snap.parent', 'U') IS NOT NULL DROP TABLE dbine_e2e_snap.parent",
            "IF SCHEMA_ID('dbine_e2e_snap') IS NOT NULL DROP SCHEMA dbine_e2e_snap",
        ];
        run_all(&cfg, &drop, true).await;
        let _drop = DropAfter(cfg.clone(), drop.to_vec());
        run_all(
            &cfg,
            &[
                "CREATE SCHEMA dbine_e2e_snap",
                "CREATE TABLE dbine_e2e_snap.parent (id int PRIMARY KEY, code varchar(20) UNIQUE)",
                "CREATE TABLE dbine_e2e_snap.child (id int PRIMARY KEY, parent_id int REFERENCES dbine_e2e_snap.parent(id) ON DELETE CASCADE, qty int CHECK (qty > 0), note varchar(50) DEFAULT 'x')",
                "EXEC sp_addextendedproperty 'MS_Description', 'una nota', 'SCHEMA', 'dbine_e2e_snap', 'TABLE', 'child', 'COLUMN', 'note'",
                "CREATE INDEX ix_z ON dbine_e2e_snap.child (qty)",
                "CREATE INDEX ix_a ON dbine_e2e_snap.child (parent_id, qty)",
                "CREATE VIEW dbine_e2e_snap.v_child AS SELECT c.id, p.code FROM dbine_e2e_snap.child c JOIN dbine_e2e_snap.parent p ON p.id = c.parent_id",
            ],
            false,
        )
        .await;
        round_trip(cfg, "tempdb", vec!["dbine_e2e_snap".into()]).await;
    }
}
