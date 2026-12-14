//! Database scripts: generate one from the database (structure, code and
//! data, into the editor or a file) and run a script file (restore a dump).
//! See docs/api-commands.md.

use crate::commands::compare_sources::{content_hash, hash_reader, write_atomic};
use crate::commands::schema::driver_of;
use crate::commands::{typed_scripts, vectors};
use crate::error::{CommandError, CommandResult};
use crate::state::{AppState, SessionEntry};
use dbine_driver::{
    kinds, DdlParts, Driver, Language, ObjectRef, QueryOutcome, ResultColumn, RowSink, RowSinkRef,
    ScriptStatement, TableSchema,
};
use dbine_schema::compare::{CodeObject, DbModel};
use dbine_schema::scope::{ObjectKey, Pick, Scope};
use dbine_schema::snapshot::{FileEntry, Snapshot, FOLDER_MODEL, MAX_BYTES, RUN_ORDER};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

/// Text for the editor stops here (bigger scripts go to a file).
const EDITOR_LIMIT: usize = 20 * 1024 * 1024;
/// Rows per INSERT statement block in data scripts.
const DATA_BATCH: usize = 500;

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(default)]
pub struct ScriptOptions {
    pub drop: bool,
    pub if_exists: bool,
    pub create: bool,
    pub indexes: bool,
    pub foreign_keys: bool,
    /// Views, routines, triggers… (objects that aren't tables).
    pub definitions: bool,
    pub data: bool,
    pub data_limit: Option<u64>,
}

#[derive(Deserialize)]
pub struct GenerateArgs {
    pub script_id: String,
    pub connection_id: String,
    pub database: String,
    pub objects: Vec<ObjectRef>,
    pub options: ScriptOptions,
    /// Write to this file; `None` returns the text.
    pub path: Option<String>,
    /// Write it for another engine (tables converted with `dbine-schema`);
    /// `None` or the source's own = the same engine.
    #[serde(default)]
    pub target_driver: Option<String>,
    /// With `options.data`, the tables whose rows go out (only those also in
    /// `objects`); `None` = every table. Apart from `options`, which is
    /// `Copy` and shared with backups.
    #[serde(default)]
    pub data_tables: Option<Vec<ObjectRef>>,
    /// `path` is a folder: one file per object, in run order, plus
    /// `model.dbine-schema.json` and `run-order.txt`. No DROP, no data.
    #[serde(default)]
    pub per_object: bool,
    /// Read from one of the company's connections (DBine Enterprise): a
    /// folder's model says so, and its AI rule follows it. Set here from
    /// the saved connection ([`with_company_flag`]), never by the caller.
    #[serde(skip)]
    pub managed: bool,
}

/// `args` with [`GenerateArgs::managed`] as the saved connection says.
pub(crate) fn with_company_flag(
    store: &dbine_core::StateStore,
    mut args: GenerateArgs,
) -> CommandResult<GenerateArgs> {
    args.managed = store.is_managed_connection(&args.connection_id)?;
    Ok(args)
}

#[derive(Serialize, Debug)]
pub struct GenerateResult {
    pub script: Option<String>,
    pub objects: usize,
    pub rows: u64,
    /// Files written (one file per object).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<usize>,
    /// What a single script says in its header comments (definitions that
    /// couldn't be read, conversion issues), for a folder.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Clone, Serialize)]
struct ScriptProgress {
    id: String,
    done: usize,
    total: usize,
    current: String,
}

/// Where the script goes: a file, text for the editor (capped), or one file
/// per object in a folder.
enum Out {
    File(std::io::BufWriter<std::fs::File>),
    Mem(String),
    Folder(Box<FolderOut>),
}

impl Out {
    fn write(&mut self, s: &str) -> std::io::Result<()> {
        match self {
            Out::File(f) => f.write_all(s.as_bytes()),
            Out::Mem(m) => {
                if m.len() + s.len() > EDITOR_LIMIT {
                    return Err(std::io::Error::other(
                        "el script supera los 20 MB: generalo a un archivo (\"Guardar en archivo…\")",
                    ));
                }
                m.push_str(s);
                Ok(())
            }
            Out::Folder(f) => f.write(s),
        }
    }

    /// What's written next belongs to this object: its own file in a
    /// folder, nothing for a single script.
    fn begin(&mut self, key: ObjectKey) -> std::io::Result<()> {
        match self {
            Out::Folder(f) => f.begin(key),
            Out::File(_) | Out::Mem(_) => Ok(()),
        }
    }
}

const PER_OBJECT_REFUSED: &str =
    "«Un archivo por objeto» va a una carpeta y no lleva DROP ni datos";
const NOT_OUR_FOLDER: &str =
    "la carpeta no está vacía y no es una carpeta de scripts de DBine: elegí una vacía";
/// A file being written, until the run ends well.
const NEW_SUFFIX: &str = ".dbine-new";

/// One file per object in a folder ("Un archivo por objeto"). Each object's
/// text goes to `<path>.dbine-new`; only when the whole run ends well are
/// they renamed into place, then the model and the run order written, then
/// the files of the previous run that weren't written again deleted. A file
/// DBine didn't write (one the folder's previous model doesn't list) is
/// never overwritten, and a failed or cancelled run leaves no `.dbine-new`.
struct FolderOut {
    /// Canonical.
    root: PathBuf,
    ext: &'static str,
    /// The folder's model from the previous run.
    old: Option<Snapshot>,
    current: Option<(ObjectKey, String)>,
    written: Vec<FileEntry>,
    taken: HashSet<String>,
    committed: bool,
}

/// `path` lies in `root` (canonical) once its existing part is resolved:
/// a symbolic link inside the folder can't send a write or a delete out.
fn inside(root: &Path, path: &Path) -> bool {
    let mut p = path;
    loop {
        if let Ok(c) = p.canonicalize() {
            return c.starts_with(root);
        }
        match p.parent() {
            Some(parent) => p = parent,
            None => return false,
        }
    }
}

impl FolderOut {
    /// The folder, refused when it holds files and isn't one DBine wrote.
    fn open(path: &str, ext: &'static str) -> CommandResult<FolderOut> {
        let io = |e: std::io::Error| CommandError::Internal(format!("{path}: {e}"));
        let dir = Path::new(path);
        std::fs::create_dir_all(dir).map_err(io)?;
        let root = dir.canonicalize().map_err(io)?;
        let model = root.join(FOLDER_MODEL);
        let old = if model.is_file() {
            Some(
                Snapshot::read(&model)
                    .map_err(|_| CommandError::BadRequest(NOT_OUR_FOLDER.into()))?,
            )
        } else {
            let busy = std::fs::read_dir(&root)
                .map_err(io)?
                .flatten()
                .any(|e| e.file_name() != ".DS_Store");
            if busy {
                return Err(CommandError::BadRequest(NOT_OUR_FOLDER.into()));
            }
            None
        };
        Ok(FolderOut {
            root,
            ext,
            old,
            current: None,
            written: Vec::new(),
            taken: HashSet::new(),
            committed: false,
        })
    }

    fn write(&mut self, s: &str) -> std::io::Result<()> {
        match &mut self.current {
            Some((_, text)) => {
                text.push_str(s);
                Ok(())
            }
            None => Err(std::io::Error::other(
                "un archivo por objeto: texto fuera de un objeto",
            )),
        }
    }

    fn begin(&mut self, key: ObjectKey) -> std::io::Result<()> {
        self.finish_current()?;
        self.current = Some((key, String::new()));
        Ok(())
    }

    fn temp_of(&self, rel: &str) -> PathBuf {
        self.root.join(format!("{rel}{NEW_SUFFIX}"))
    }

    /// The current object's text to its `.dbine-new` file (none when it
    /// wrote nothing).
    fn finish_current(&mut self) -> std::io::Result<()> {
        let Some((key, text)) = self.current.take() else {
            return Ok(());
        };
        if text.is_empty() {
            return Ok(());
        }
        let rel = object_path(
            key.schema.as_deref(),
            &key.kind,
            &key.name,
            self.ext,
            &mut self.taken,
        );
        let tmp = self.temp_of(&rel);
        let outside = || std::io::Error::other(format!("{rel}: fuera de la carpeta"));
        if !inside(&self.root, &tmp) {
            return Err(outside());
        }
        if let Some(parent) = tmp.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if !inside(&self.root, &tmp) {
            return Err(outside());
        }
        // Counted before it's written, so a failed write is cleaned up too.
        self.written.push(FileEntry {
            path: rel,
            sha256: content_hash(text.as_bytes()),
            order: self.written.len() as u32 + 1,
            object: Some(key),
        });
        write_new(&tmp, text.as_bytes())
    }

    /// Everything into place: the files, the model and the run order, then
    /// the previous run's files that weren't written again are deleted.
    /// The files written, and what was kept of the previous run's (not a
    /// file DBine writes, or edited since).
    fn commit(&mut self, mut model: Snapshot) -> CommandResult<(usize, Vec<String>)> {
        let io = |e: std::io::Error| CommandError::Internal(e.to_string());
        self.finish_current().map_err(io)?;
        let ours: HashSet<String> = self
            .old
            .iter()
            .flat_map(|o| &o.files)
            .map(|f| f.path.to_lowercase())
            .collect();
        for f in &self.written {
            let target = self.root.join(&f.path);
            if target.symlink_metadata().is_ok() && !ours.contains(&f.path.to_lowercase()) {
                return Err(CommandError::BadRequest(format!(
                    "ya existe {} y no lo escribió DBine",
                    f.path
                )));
            }
        }
        for f in &self.written {
            std::fs::rename(self.temp_of(&f.path), self.root.join(&f.path)).map_err(io)?;
        }
        model.files = self.written.clone();
        write_atomic(&self.root.join(FOLDER_MODEL), &model.to_json())?;
        let order: String = self
            .written
            .iter()
            .map(|f| format!("{}\n", f.path))
            .collect();
        write_atomic(&self.root.join(RUN_ORDER), &order)?;
        self.committed = true;
        // The previous run's files that weren't written again go, but only
        // a file with the shape DBine gives its scripts and the content it
        // wrote: the old model is a file anyone can edit, so it never picks
        // what's deleted (`.git/index`, a README), and a script edited by
        // hand stays.
        let now: HashSet<String> = self.written.iter().map(|f| f.path.to_lowercase()).collect();
        let mut kept = Vec::new();
        for f in self.old.iter().flat_map(|o| &o.files) {
            if now.contains(&f.path.to_lowercase()) {
                continue;
            }
            let stale = self.root.join(&f.path);
            let Ok(meta) = stale.symlink_metadata() else {
                continue;
            };
            let ours = generated_shape(&f.path)
                && meta.is_file()
                && inside(&self.root, &stale)
                && std::fs::File::open(&stale)
                    .ok()
                    .and_then(|file| {
                        let mut budget = MAX_BYTES;
                        hash_reader(file, &mut budget).ok().flatten()
                    })
                    .is_some_and(|h| h == f.sha256);
            if ours {
                let _ = std::fs::remove_file(&stale);
            } else {
                kept.push(format!(
                    "{}: se dejó en la carpeta porque no es un script que DBine escribió tal cual",
                    f.path
                ));
            }
        }
        Ok((self.written.len(), kept))
    }
}

impl Drop for FolderOut {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        for f in &self.written {
            let tmp = self.temp_of(&f.path);
            let _ = std::fs::remove_file(&tmp);
            // The folders made for it, when nothing else is in them.
            let mut dir = tmp.parent();
            while let Some(d) = dir.filter(|d| *d != self.root && d.starts_with(&self.root)) {
                if std::fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
        }
    }
}

/// A path segment: the characters a file name can't have become `_`, no
/// leading or trailing dots or spaces, Windows' device names prefixed, at
/// most 120 bytes.
fn path_segment(s: &str) -> String {
    let n: String = s
        .chars()
        .map(|c| {
            if r#"/\:*?"<>|"#.contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let edge = |c: char| c == '.' || c.is_whitespace();
    let mut n = n.trim_matches(edge).to_string();
    if n.len() > 120 {
        let mut cut = 120;
        while !n.is_char_boundary(cut) {
            cut -= 1;
        }
        n.truncate(cut);
        n = n.trim_matches(edge).to_string();
    }
    if n.is_empty() {
        n = "_".into();
    }
    if windows_device(&n) {
        n.insert(0, '_');
    }
    n
}

/// A name Windows keeps for a device, whatever follows its first dot and
/// whatever spaces or dots end that stem (`NUL .x`): CON, PRN, AUX, NUL,
/// CONIN$, CONOUT$, COM0–9 and LPT0–9, with ¹ ² ³ as digits too.
fn windows_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    let stem = stem
        .trim_end_matches(|c: char| c == '.' || c.is_whitespace())
        .to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let Some(rest) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
    else {
        return false;
    };
    let mut digits = rest.chars();
    matches!(
        (digits.next(), digits.next()),
        (Some('0'..='9' | '¹' | '²' | '³'), None)
    )
}

/// A path as DBine writes its scripts: `<schema>/<kind>/<name>.<ext>` or
/// `<kind>/<name>.<ext>`, each segment already as [`path_segment`] leaves
/// it and the extension one of the script languages'.
fn generated_shape(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    if !(2..=3).contains(&parts.len()) || parts.iter().any(|p| path_segment(p) != *p) {
        return false;
    }
    let last = parts[parts.len() - 1];
    last.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty() && ["sql", "cql", "js", "graphql", "txt"].contains(&ext)
    })
}

/// Writes a new file at `path`, never through what's there: a link (even a
/// dangling one) or a leftover at that name is removed first, and the file
/// is created only if nothing took its place meanwhile.
pub(crate) fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    f.write_all(bytes)?;
    f.flush()
}

/// `<schema>/<kind>/<name>.<ext>` (no schema level when there's none), each
/// segment made safe and the whole path unique ignoring case (`~2`, `~3`…
/// before the extension).
fn object_path(
    schema: Option<&str>,
    kind: &str,
    name: &str,
    ext: &str,
    taken: &mut HashSet<String>,
) -> String {
    let mut dir = String::new();
    if let Some(sc) = schema.filter(|s| !s.is_empty()) {
        dir.push_str(&path_segment(sc));
        dir.push('/');
    }
    dir.push_str(&path_segment(kind));
    dir.push('/');
    let stem = path_segment(name);
    let mut n = 1;
    loop {
        let candidate = if n == 1 {
            format!("{dir}{stem}.{ext}")
        } else {
            format!("{dir}{stem}~{n}.{ext}")
        };
        if taken.insert(candidate.to_lowercase()) {
            return candidate;
        }
        n += 1;
    }
}

/// The script language's file extension (as the generator dialog's).
fn script_extension(language: Language) -> &'static str {
    match language {
        Language::Sql => "sql",
        Language::Cql => "cql",
        Language::Json => "js",
        Language::Graphql => "graphql",
        _ => "txt",
    }
}

/// Rows of one object written as the driver's insert script, in batches.
struct InsertSink {
    driver: &'static Arc<dyn Driver>,
    target: ObjectRef,
    /// Source column → target column (another engine may rename them).
    rename: HashMap<String, String>,
    columns: Vec<String>,
    /// The target's vector columns (by its names), from its table.
    vector_columns: HashSet<String>,
    /// The source's engine when it's the target's too: a column its driver
    /// marks as vectors is one in the target.
    same_engine: Option<&'static str>,
    /// Which of `columns` hold vectors: their cells go to the script as
    /// arrays.
    vectors: Vec<bool>,
    /// The target table's columns with their types (its describe, by its
    /// names), and the vector each holds.
    target_types: Vec<ResultColumn>,
    /// `columns` with their types: the target table's, else (same engine)
    /// the source result's; the script writes each value as its column
    /// takes it.
    types: Vec<ResultColumn>,
    buf: Vec<Vec<Value>>,
    out: Arc<Mutex<Out>>,
    rows: u64,
}

impl InsertSink {
    fn flush(&mut self) -> std::io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let rows = vectors::script_rows(&self.vectors, std::mem::take(&mut self.buf));
        let text =
            typed_scripts::insert_columns(self.driver.as_ref(), &self.target, &self.types, &rows)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut out = self.out.lock().expect("script output");
        out.write(&text)?;
        out.write("\n")
    }
}

impl RowSink for InsertSink {
    fn begin(&mut self, index: usize, columns: &[ResultColumn]) -> std::io::Result<()> {
        if index == 0 {
            self.columns = columns
                .iter()
                .map(|c| {
                    self.rename
                        .get(&c.name)
                        .cloned()
                        .unwrap_or_else(|| c.name.clone())
                })
                .collect();
            self.vectors = columns
                .iter()
                .zip(&self.columns)
                .map(|(c, name)| {
                    self.vector_columns.contains(name)
                        || self
                            .same_engine
                            .is_some_and(|id| vectors::of_column(id, c).is_some_and(|m| !m.sparse))
                })
                .collect();
            self.types = columns
                .iter()
                .zip(&self.columns)
                .map(|(c, name)| {
                    let table =
                        typed_scripts::for_names(std::slice::from_ref(name), &self.target_types)
                            .remove(0);
                    let mut t = match self.same_engine {
                        // The same engine: the source's result says it too.
                        Some(_) if table.type_name.is_empty() => ResultColumn {
                            name: name.clone(),
                            ..c.clone()
                        },
                        _ => table,
                    };
                    if t.vector.is_none() {
                        t.vector = self.same_engine.and_then(|id| vectors::of_column(id, c));
                    }
                    t
                })
                .collect();
        }
        Ok(())
    }
    fn row(&mut self, index: usize, row: &[Value]) -> std::io::Result<()> {
        if index != 0 {
            return Ok(());
        }
        self.buf.push(row.to_vec());
        self.rows += 1;
        if self.buf.len() >= DATA_BATCH {
            self.flush()?;
        }
        Ok(())
    }
}

fn is_table(kind: &str) -> bool {
    kind == kinds::TABLE || kind == kinds::COLLECTION
}

/// The tables whose data goes out: those of `tables` that `picked` names
/// (kind, schema and name; an empty schema is no schema), or all of them
/// when nothing was picked (`None`). A picked table that isn't in `tables`
/// is ignored.
fn data_tables<'a>(tables: &[&'a ObjectRef], picked: Option<&[ObjectRef]>) -> Vec<&'a ObjectRef> {
    let Some(picked) = picked else {
        return tables.to_vec();
    };
    let same = |a: &ObjectRef, b: &ObjectRef| {
        a.kind == b.kind && a.schema() == b.schema() && a.name == b.name
    };
    tables
        .iter()
        .copied()
        .filter(|t| picked.iter().any(|p| same(t, p)))
        .collect()
}

/// `tables` with each one after the tables its foreign keys reference (a
/// table referencing itself doesn't count), otherwise in their own order:
/// the order to create and fill them in, and reversed, to drop them. An
/// engine that writes the keys inside CREATE TABLE (DuckDB, SQLite) or
/// checks them while rows go in needs the referenced table first, and one
/// can't drop a table another one still references (issue #240). Tables in
/// a cycle keep their own order among themselves. `schema` gives each
/// table's structure (none: it references nothing). Names match ignoring
/// case, and a key without a schema points to its own table's.
fn by_references<'a, 's>(
    tables: &[&'a ObjectRef],
    schema: impl Fn(&ObjectRef) -> Option<&'s TableSchema>,
) -> Vec<&'a ObjectRef> {
    use std::collections::BTreeSet;
    let key = |sc: Option<&str>, name: &str| {
        (
            sc.filter(|s| !s.is_empty()).map(str::to_lowercase),
            name.to_lowercase(),
        )
    };
    let keys: Vec<_> = tables
        .iter()
        .map(|o| match schema(o) {
            Some(t) => key(t.schema.as_deref(), &t.name),
            None => key(o.schema(), &o.name),
        })
        .collect();
    let find = |sc: Option<&str>, name: &str| {
        let (sc, name) = key(sc, name);
        keys.iter()
            .position(|(s, n)| *n == name && (s == &sc || s.is_none() || sc.is_none()))
    };
    // What each table references, and who references it.
    let n = tables.len();
    let mut needs = vec![0usize; n];
    let mut users: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, o) in tables.iter().enumerate() {
        let Some(t) = schema(o) else { continue };
        let mut refs: Vec<usize> = t
            .foreign_keys
            .iter()
            .filter_map(|fk| {
                find(
                    fk.ref_schema.as_deref().or(t.schema.as_deref()),
                    &fk.ref_table,
                )
            })
            .filter(|&j| j != i)
            .collect();
        refs.sort_unstable();
        refs.dedup();
        needs[i] = refs.len();
        for j in refs {
            users[j].push(i);
        }
    }
    // Ready tables by their place in `tables`; in a cycle, the first one
    // left goes anyway.
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| needs[i] == 0).collect();
    let mut placed = vec![false; n];
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        let i = match ready.pop_first() {
            Some(i) => i,
            None => (0..n).find(|&i| !placed[i]).expect("a table left"),
        };
        if placed[i] {
            continue;
        }
        placed[i] = true;
        out.push(tables[i]);
        for &u in &users[i] {
            needs[u] = needs[u].saturating_sub(1);
            if needs[u] == 0 && !placed[u] {
                ready.insert(u);
            }
        }
    }
    out
}

/// Statements around the tables' DROPs so each table can go whatever
/// references it (issue #240): an engine refuses to drop a table that
/// another one's foreign key points to, and tables in a cycle have no
/// order that works. MySQL and its family, and SQLite, stop checking the
/// keys meanwhile, as `mysqldump` does (MySQL's turn back on only at the
/// end of the script, see [`generate`]); PostgreSQL and SQL Server drop the
/// tables' own keys first, as `pg_dump --clean` does (only those the engine
/// writes: `has_keys`). Elsewhere the tables' order is what helps
/// ([`by_references`]); Oracle's DROP already takes `CASCADE CONSTRAINTS`.
fn unlock_references(
    dialect: &str,
    tables: &[TableSchema],
    if_exists: bool,
    has_keys: impl Fn(&TableSchema) -> bool,
) -> (Vec<String>, Vec<String>) {
    use dbine_driver::sql::{qualified_name, quote_ident, Quote};
    if tables.iter().all(|t| t.foreign_keys.is_empty()) {
        return (Vec::new(), Vec::new());
    }
    // The keys a statement of their own drops (SQLite and DuckDB write them
    // inside CREATE TABLE, unnamed).
    let keyed: Vec<&TableSchema> = tables
        .iter()
        .filter(|t| !t.foreign_keys.is_empty() && has_keys(t))
        .collect();
    let named = |t: &TableSchema| -> Vec<String> {
        t.foreign_keys
            .iter()
            .filter_map(|fk| fk.name.clone())
            .filter(|n| !n.is_empty())
            .collect()
    };
    let schema = |t: &TableSchema| t.schema.clone().filter(|s| !s.is_empty());
    match dialect {
        "mysql" => (
            vec!["SET FOREIGN_KEY_CHECKS = 0;".into()],
            vec!["SET FOREIGN_KEY_CHECKS = 1;".into()],
        ),
        "sqlite" => (
            vec!["PRAGMA foreign_keys = OFF;".into()],
            vec!["PRAGMA foreign_keys = ON;".into()],
        ),
        "postgres" => {
            let mut v = Vec::new();
            for t in &keyed {
                let table = qualified_name(Quote::Double, schema(t).as_deref(), &t.name);
                for fk in named(t) {
                    let fk = quote_ident(Quote::Double, &fk);
                    v.push(if if_exists {
                        format!("ALTER TABLE IF EXISTS {table} DROP CONSTRAINT IF EXISTS {fk};")
                    } else {
                        format!("ALTER TABLE {table} DROP CONSTRAINT {fk};")
                    });
                }
            }
            (v, Vec::new())
        }
        "mssql" => {
            let mut v = Vec::new();
            for t in &keyed {
                let sc = schema(t);
                let table = qualified_name(Quote::Bracket, sc.as_deref(), &t.name);
                for fk in named(t) {
                    let drop = format!(
                        "ALTER TABLE {table} DROP CONSTRAINT {};",
                        quote_ident(Quote::Bracket, &fk)
                    );
                    v.push(if if_exists {
                        // A key belongs to its table's schema.
                        let id = qualified_name(Quote::Bracket, sc.as_deref(), &fk);
                        format!(
                            "IF OBJECT_ID(N'{}', N'F') IS NOT NULL\n    {drop}",
                            id.replace('\'', "''")
                        )
                    } else {
                        drop
                    });
                }
            }
            (v, Vec::new())
        }
        _ => (Vec::new(), Vec::new()),
    }
}

/// Text for a `--` or `//` comment line of a generated script: a name from
/// the server can't end the comment and turn the rest of the line into a
/// statement. Line breaks (CR, LF, NEL, U+2028/U+2029) and other control
/// characters become `?`.
pub(crate) fn comment_text(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// `DROP VIEW …` and friends for objects that aren't tables (SQL and CQL
/// engines, MongoDB views).
pub(crate) fn drop_other(driver: &dyn Driver, obj: &ObjectRef, if_exists: bool) -> Option<String> {
    let id = driver.info().id;
    // A MongoDB view is a collection: dropping it doesn't touch its source.
    if matches!(id, "mongodb" | "ferretdb" | "documentdb") && obj.kind == kinds::VIEW {
        return Some(format!(
            "db.getCollection({}).drop()",
            serde_json::to_string(&obj.name).unwrap_or_default()
        ));
    }
    // OrientDB functions are records of OFunction.
    if id == "orientdb" && obj.kind == kinds::FUNCTION {
        return Some(format!(
            "DELETE FROM OFunction WHERE name = '{}'",
            obj.name.replace('\\', "\\\\").replace('\'', "\\'")
        ));
    }
    // CQL drops the same way (keyspace-qualified, double quotes).
    if !matches!(driver.info().language, Language::Sql | Language::Cql) {
        return None;
    }
    // SQL Server's full-text catalogs and stoplists: no schema, and no
    // `IF EXISTS` in their DROP.
    if driver.info().dialect == "mssql"
        && matches!(obj.kind.as_str(), "fulltext_catalog" | "fulltext_stoplist")
    {
        let (view, what) = if obj.kind == "fulltext_catalog" {
            ("sys.fulltext_catalogs", "FULLTEXT CATALOG")
        } else {
            ("sys.fulltext_stoplists", "FULLTEXT STOPLIST")
        };
        let drop = format!(
            "DROP {what} {};",
            dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Bracket, &obj.name)
        );
        return Some(if if_exists {
            format!(
                "IF EXISTS (SELECT 1 FROM {view} WHERE name = N'{}')\n    {drop}",
                obj.name.replace('\'', "''")
            )
        } else {
            drop
        });
    }
    let keyword = match obj.kind.as_str() {
        kinds::VIEW => "VIEW",
        kinds::MATERIALIZED_VIEW => "MATERIALIZED VIEW",
        kinds::PROCEDURE => "PROCEDURE",
        kinds::FUNCTION => "FUNCTION",
        kinds::TRIGGER => "TRIGGER",
        // CUBRID's sequences are serials; Mimer's types are domains.
        kinds::SEQUENCE if driver.info().id == "cubrid" => "SERIAL",
        kinds::SEQUENCE => "SEQUENCE",
        kinds::SYNONYM => "SYNONYM",
        kinds::STREAM => "STREAM",
        kinds::TYPE if matches!(driver.info().id, "mimer" | "firebird") => "DOMAIN",
        kinds::TYPE => "TYPE",
        "domain" => "DOMAIN",
        "virtual_table" => "TABLE",
        "dictionary" => "DICTIONARY",
        _ => return None,
    };
    let dialect = driver.info().dialect;
    let quote = match dialect {
        "mssql" | "sybase" => dbine_driver::sql::Quote::Bracket,
        "mysql" | "bigquery" | "spanner" | "hive" | "clickhouse" | "sparksql" | "databricks"
        | "orientdb" | "tdengine" => dbine_driver::sql::Quote::backtick_for(dialect),
        _ => dbine_driver::sql::Quote::Double,
    };
    // These don't take (or may not take) `IF EXISTS` in DROP (Oracle only
    // from 23ai); the object is there anyway when a compare drops it.
    let no_if_exists = matches!(dialect, "db2" | "teradata" | "oracle" | "sybase")
        || matches!(
            driver.info().id,
            "hana"
                | "netezza"
                | "dameng"
                | "altibase"
                | "cubrid"
                | "ingres"
                | "mimer"
                | "edb"
                | "firebird"
        );
    let if_exists = if_exists && !no_if_exists;
    // Oracle and HANA list public synonyms under the schema PUBLIC.
    if obj.kind == kinds::SYNONYM
        && obj
            .schema()
            .is_some_and(|s| s.eq_ignore_ascii_case("PUBLIC"))
        && matches!(driver.info().id, "oracle" | "oracle_adb" | "hana")
    {
        return Some(format!(
            "DROP PUBLIC SYNONYM {};",
            dbine_driver::sql::quote_ident(quote, &obj.name)
        ));
    }
    // TDengine's streams aren't qualified with a database (`DROP STREAM db.s`
    // is a syntax error), even though the explorer lists them under one.
    let schema = if obj.kind == kinds::STREAM && driver.info().id == "tdengine" {
        None
    } else {
        obj.schema()
    };
    let name = dbine_driver::sql::qualified_name(quote, schema, &obj.name);
    // An Oracle type something depends on is only dropped with FORCE.
    let force = if obj.kind == kinds::TYPE
        && dialect == "oracle"
        && !matches!(driver.info().id, "dameng")
    {
        " FORCE"
    } else {
        ""
    };
    Some(format!(
        "DROP {keyword} {}{name}{force};",
        if if_exists { "IF EXISTS " } else { "" }
    ))
}

#[tauri::command(rename_all = "camelCase")]
pub async fn generate_script(
    app: AppHandle,
    state: State<'_, AppState>,
    args: GenerateArgs,
) -> CommandResult<GenerateResult> {
    let args = with_company_flag(&state.store, args)?;
    let driver = driver_of(&state, &args.connection_id)?;
    let key = format!("script:{}", args.script_id);
    // Reading only: the script is written, never run here.
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, true)
        .await?;
    let res = generate(Some(&app), driver, &entry, &args).await;
    state.sessions.remove(&key);
    // A folder cleans up after itself, and only what it wrote.
    if res.is_err() && !args.per_object {
        if let Some(p) = &args.path {
            let _ = std::fs::remove_file(p);
        }
    }
    res
}

pub(crate) async fn generate(
    // `None`: no window to tell the progress to (a scheduled task).
    app: Option<&AppHandle>,
    driver: &'static Arc<dyn Driver>,
    entry: &Arc<SessionEntry>,
    args: &GenerateArgs,
) -> CommandResult<GenerateResult> {
    let o = args.options;
    let io = |e: std::io::Error| CommandError::Internal(e.to_string());
    let per_object = args.per_object;
    if per_object && (args.path.is_none() || o.drop || o.data) {
        return Err(CommandError::BadRequest(PER_OBJECT_REFUSED.into()));
    }
    // Another engine: the tables are converted and its driver writes.
    let src_id = driver.info().id;
    let other_engine = args
        .target_driver
        .as_deref()
        .filter(|t| !t.is_empty() && *t != src_id);
    let w: &'static Arc<dyn Driver> = match other_engine {
        Some(t) => dbine_drivers::find(t).ok_or_else(|| {
            CommandError::BadRequest(format!("esta versión no incluye el driver '{t}'"))
        })?,
        None => driver,
    };
    let out = Arc::new(Mutex::new(match &args.path {
        Some(p) if per_object => Out::Folder(Box::new(FolderOut::open(
            p,
            script_extension(w.info().language),
        )?)),
        Some(p) => Out::File(std::io::BufWriter::new(
            std::fs::File::create(p).map_err(io)?,
        )),
        None => Out::Mem(String::new()),
    }));
    let write = |s: &str| out.lock().expect("script output").write(s).map_err(io);
    // The object the next statements create (its own file in a folder).
    let begin = |schema: Option<&str>, kind: &str, name: &str| {
        out.lock()
            .expect("script output")
            .begin(ObjectKey {
                schema: schema.filter(|s| !s.is_empty()).map(str::to_string),
                kind: kind.to_string(),
                name: name.to_string(),
            })
            .map_err(io)
    };
    // A folder's model: the tables and code it writes.
    let mut model_objects: Vec<CodeObject> = Vec::new();
    let keep_code = |list: &mut Vec<CodeObject>, obj: &ObjectRef, def: &str| {
        if per_object && crate::commands::compare::CODE_KINDS.contains(&obj.kind.as_str()) {
            list.push(CodeObject {
                kind: obj.kind.clone(),
                schema: obj.schema.clone(),
                name: obj.name.clone(),
                definition: def.to_string(),
            });
        }
    };
    let sep = w.script_separator();
    let end_block = |text: &str| -> String {
        let t = text.trim_end();
        match (
            sep.is_empty(),
            w.info().language == Language::Sql && !t.ends_with(';'),
        ) {
            (false, _) => format!("{t}\n{sep}\n\n"),
            (true, true) => format!("{t};\n\n"),
            (true, false) => format!("{t}\n\n"),
        }
    };

    let mut s = entry.session.lock().await;
    let schemas: HashMap<(Option<String>, String), TableSchema> =
        if o.create || o.indexes || o.foreign_keys || o.drop || o.data {
            s.database_schema()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|t| ((t.schema.clone(), t.name.clone()), t))
                .collect()
        } else {
            HashMap::new()
        };
    // Converted for the other engine, keyed by the source's name.
    type Key = (Option<String>, String);
    let mut renames: HashMap<Key, HashMap<String, String>> = HashMap::new();
    let mut notes: Vec<String> = Vec::new();
    let schemas: HashMap<Key, TableSchema> = match other_engine {
        None => {
            // Definitions the source couldn't read (no VIEW DEFINITION…).
            for o in args.objects.iter().filter(|o| is_table(&o.kind)) {
                if let Some(t) = schemas.get(&(o.schema.clone(), o.name.clone())) {
                    notes.extend(t.warnings.iter().cloned());
                }
            }
            schemas
        }
        Some(t) => {
            let sel: Vec<TableSchema> = args
                .objects
                .iter()
                .filter(|o| is_table(&o.kind))
                .filter_map(|o| schemas.get(&(o.schema.clone(), o.name.clone())).cloned())
                .collect();
            // Each table stays in its schema (they're created first), so
            // same-named tables in two schemas don't collide.
            let opts = dbine_schema::Options {
                keep_schemas: w.info().has_schemas,
                rename_schemas: crate::commands::migration::default_schema_rename(
                    driver.info().dialect,
                    w.info().dialect,
                ),
                ..dbine_schema::Options::default()
            }
            .for_target(&**w);
            let conv = dbine_schema::convert(&sel, src_id, t, &opts)
                .map_err(|e| CommandError::BadRequest(e.to_string()))?;
            for i in &conv.issues {
                if matches!(
                    i.severity,
                    dbine_schema::Severity::Loss | dbine_schema::Severity::Dropped
                ) {
                    notes.push(format!(
                        "{}{}: {}",
                        i.table,
                        i.object
                            .as_deref()
                            .map(|o| format!(" · {o}"))
                            .unwrap_or_default(),
                        i.message
                    ));
                }
            }
            let mut m = HashMap::new();
            for (src, dst) in sel.iter().zip(conv.tables) {
                let key = (src.schema.clone(), src.name.clone());
                let qualified = src
                    .schema
                    .as_deref()
                    .map_or(src.name.clone(), |sc| format!("{sc}.{}", src.name));
                let r: HashMap<String, String> = conv
                    .columns
                    .iter()
                    .filter(|c| {
                        (c.table == src.name || c.table == qualified) && !c.column.is_empty()
                    })
                    .map(|c| (c.column.clone(), c.target_column.clone()))
                    .collect();
                renames.insert(key.clone(), r);
                m.insert(key, dst);
            }
            m
        }
    };
    let table_schema = |obj: &ObjectRef| {
        schemas
            .get(&(obj.schema.clone(), obj.name.clone()))
            .cloned()
    };

    let tables: Vec<&ObjectRef> = args.objects.iter().filter(|o| is_table(&o.kind)).collect();
    // Each table after the ones it references: created and filled in this
    // order, dropped in the reverse one.
    let tables = by_references(&tables, |obj| {
        schemas.get(&(obj.schema.clone(), obj.name.clone()))
    });
    let others: Vec<&ObjectRef> = args.objects.iter().filter(|o| !is_table(&o.kind)).collect();
    let (triggers, code): (Vec<&&ObjectRef>, Vec<&&ObjectRef>) =
        others.iter().partition(|o| o.kind == kinds::TRIGGER);
    // What the tables may use (types, domains, sequences: a column's type
    // or default) goes before them and is dropped after them; the rest of
    // the code (views, routines) the other way round.
    let (early, late): (Vec<&&ObjectRef>, Vec<&&ObjectRef>) = code
        .iter()
        .copied()
        .partition(|o| crate::commands::compare::TABLE_PREREQS.contains(&o.kind.as_str()));
    // The tables whose rows go out (step 5).
    let with_data: Vec<&ObjectRef> = if o.data {
        data_tables(&tables, args.data_tables.as_deref())
    } else {
        Vec::new()
    };
    // Code (views, routines, triggers) only goes out on the same engine.
    let same_engine = other_engine.is_none();
    // Exactly the steps the loops below take, so `done` ends at `total`.
    let total = [
        (
            o.drop,
            tables.len() + if same_engine { others.len() } else { 0 },
        ),
        (o.create || o.indexes, tables.len()),
        (o.definitions && same_engine, code.len()),
        (o.data, with_data.len()),
        (o.foreign_keys, tables.len()),
        (o.definitions && same_engine, triggers.len()),
    ]
    .iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| n)
    .sum::<usize>();
    let mut done = 0usize;
    let cancelled = || entry.cancelled.load(Ordering::SeqCst);
    // Fast steps are throttled; `force` is for the first and last event and
    // for steps that may take long (a table's rows).
    let last_emit = Mutex::new(None::<std::time::Instant>);
    let progress = |done: usize, current: &str, force: bool| {
        let now = std::time::Instant::now();
        let mut last = last_emit.lock().expect("script progress");
        if !force
            && last.is_some_and(|t| now.duration_since(t) < std::time::Duration::from_millis(150))
        {
            return;
        }
        *last = Some(now);
        if let Some(app) = app {
            let _ = app.emit(
                "script-progress",
                ScriptProgress {
                    id: args.script_id.clone(),
                    done,
                    total,
                    current: current.to_string(),
                },
            );
        }
    };
    progress(0, "", true);
    let label = |obj: &ObjectRef| {
        obj.schema()
            .map_or(obj.name.clone(), |sc| format!("{sc}.{}", obj.name))
    };

    if !per_object && matches!(driver.info().language, Language::Sql | Language::Cql) {
        write(&format!(
            "-- DBine · script de {} · {}\n\n",
            if args.database.is_empty() {
                "la base".into()
            } else {
                comment_text(&args.database)
            },
            chrono::Local::now().format("%Y-%m-%d %H:%M")
        ))?;
        if other_engine.is_none() && !notes.is_empty() {
            let mut head = "-- Lo que no se pudo leer del origen y queda afuera:\n".to_string();
            for n in &notes {
                head.push_str(&format!("--   - {}\n", comment_text(n)));
            }
            write(&format!("{head}\n"))?;
        }
    }

    if let Some(t) = other_engine {
        let c = if w.info().language == Language::Sql {
            "--"
        } else {
            "//"
        };
        let mut head = format!("{c} Convertido de {} a {}: tipos, valores por defecto, claves e índices (dbine-schema).\n", driver.info().name, w.info().name);
        if o.definitions && !others.is_empty() {
            head.push_str(&format!("{c} Vistas, rutinas y triggers no se convierten a otro motor: se omitieron {} objeto(s).\n", others.len()));
            if per_object {
                notes.push(format!(
                    "Vistas, rutinas y triggers no se convierten a otro motor: se omitieron {} objeto(s).",
                    others.len()
                ));
            }
        }
        if !notes.is_empty() {
            head.push_str(&format!("{c} Observaciones de la conversión:\n"));
            for n in &notes {
                head.push_str(&format!("{c}   - {}\n", comment_text(n)));
            }
        }
        let _ = t;
        if !per_object {
            write(&format!("{head}\n"))?;
        }
        // The schemas the converted tables go to.
        if (o.create || o.drop) && w.info().has_schemas {
            let mut seen: Vec<String> = Vec::new();
            for t in schemas.values() {
                if let Some(sc) = t.schema.as_deref().filter(|s| !s.is_empty()) {
                    if !seen.iter().any(|x| x == sc) {
                        seen.push(sc.to_string());
                    }
                }
            }
            seen.sort();
            for sc in seen {
                if let Some(stmt) = crate::commands::migration::create_schema(w.info().dialect, &sc)
                {
                    begin(Some(sc.as_str()), "schema", &sc)?;
                    write(&end_block(&stmt))?;
                }
            }
        }
    }
    // The same engine: the schemas the objects go to, which another
    // database may not have (issue #240). Only on engines where creating
    // one that exists does nothing.
    let guarded_schemas = matches!(driver.info().dialect, "postgres" | "mssql")
        || matches!(src_id, "duckdb" | "duckdb_files");
    if other_engine.is_none() && guarded_schemas && (o.create || o.definitions) {
        let mut seen: Vec<&str> = args
            .objects
            .iter()
            .filter_map(|obj| obj.schema())
            .filter(|s| !s.is_empty())
            .collect();
        seen.sort_unstable();
        seen.dedup();
        for sc in seen {
            if let Some(stmt) = crate::commands::migration::create_schema(driver.info().dialect, sc)
            {
                begin(Some(sc), "schema", sc)?;
                write(&end_block(&stmt))?;
            }
        }
    }

    // What turns the key checks back on at the end of the script (MySQL).
    let mut relock_at_end: Vec<String> = Vec::new();
    // 1. DROP, the other way round from what follows: triggers, views and
    //    routines (they may use the tables), the tables (each before the
    //    ones it references, their keys out of the way), and last what the
    //    tables used.
    if o.drop {
        let pg = driver.info().dialect == "postgres";
        for obj in triggers
            .iter()
            .rev()
            .chain(late.iter().rev())
            .filter(|_| same_engine)
        {
            if cancelled() {
                return Err(CommandError::Cancelled);
            }
            progress(done, &label(obj), false);
            // PostgreSQL drops a trigger `ON` its table and overloaded
            // routines one by one: their definitions say how. A trigger
            // whose table isn't known goes with its table's DROP.
            let reads = pg
                && matches!(
                    obj.kind.as_str(),
                    kinds::TRIGGER | kinds::FUNCTION | kinds::PROCEDURE
                );
            let definition = if reads {
                s.definition(obj).await.ok().flatten().unwrap_or_default()
            } else {
                String::new()
            };
            let object = dbine_schema::compare::CodeObject {
                kind: obj.kind.clone(),
                schema: obj.schema.clone(),
                name: obj.name.clone(),
                definition,
            };
            let skip = pg && obj.kind == kinds::TRIGGER && object.definition.is_empty();
            if !skip {
                let drops = crate::commands::compare::drop_statements(
                    driver.as_ref(),
                    &object,
                    o.if_exists,
                );
                for d in drops.unwrap_or_default() {
                    write(&end_block(&d))?;
                }
            }
            done += 1;
        }
        let dropped: Vec<TableSchema> = tables.iter().filter_map(|&t| table_schema(t)).collect();
        // Only the keys the engine writes (as step 5b asks it).
        let (unlock, relock) = unlock_references(w.info().dialect, &dropped, o.if_exists, |t| {
            w.table_ddl(
                t,
                DdlParts {
                    foreign_keys: true,
                    ..Default::default()
                },
            )
            .is_ok_and(|s| !s.trim().is_empty())
        });
        for stmt in &unlock {
            write(&end_block(stmt))?;
        }
        for obj in tables.iter().rev() {
            progress(done, &label(obj), false);
            if let Some(t) = table_schema(obj) {
                let ddl = w.table_ddl(
                    &t,
                    DdlParts {
                        drop: true,
                        if_exists: o.if_exists,
                        ..Default::default()
                    },
                )?;
                write(&end_block(&ddl))?;
            }
            done += 1;
        }
        // MySQL and its family keep the checks off until the script ends,
        // as a dump does: the tables, their rows and their keys go in
        // unchecked, so a key to a table the copy doesn't have (one the
        // source kept with the checks off, or a table left out of the
        // copy) restores too (issue #346).
        if w.info().dialect == "mysql" {
            relock_at_end = relock;
        } else {
            for stmt in &relock {
                write(&end_block(stmt))?;
            }
        }
        for obj in early.iter().rev().filter(|_| same_engine) {
            progress(done, &label(obj), false);
            if let Some(d) = drop_other(driver.as_ref(), obj, o.if_exists) {
                write(&end_block(&d))?;
            }
            done += 1;
        }
    }
    // 2. What the tables use (types, domains, sequences: a column's type or
    //    default), then the tables and their indexes.
    if o.definitions && same_engine {
        for obj in &early {
            if cancelled() {
                return Err(CommandError::Cancelled);
            }
            progress(done, &label(obj), false);
            if let Some(def) = s.definition(obj).await? {
                begin(obj.schema(), &obj.kind, &obj.name)?;
                write(&end_block(&def))?;
                keep_code(&mut model_objects, obj, &def);
            }
            done += 1;
        }
    }
    if o.create || o.indexes {
        for obj in &tables {
            if cancelled() {
                return Err(CommandError::Cancelled);
            }
            progress(done, &label(obj), false);
            match table_schema(obj) {
                Some(t) => {
                    let parts = DdlParts {
                        create: o.create,
                        indexes: o.indexes,
                        if_exists: o.if_exists && !o.drop,
                        ..Default::default()
                    };
                    begin(t.schema.as_deref(), &t.kind, &t.name)?;
                    write(&end_block(&w.table_ddl(&t, parts)?))?;
                }
                // Engines that report no structure: their own source, if any.
                None => {
                    if let Some(def) = s.definition(obj).await? {
                        begin(obj.schema(), &obj.kind, &obj.name)?;
                        write(&end_block(&def))?;
                    }
                }
            }
            done += 1;
        }
    }
    // 4. Views, routines… (triggers wait until the data is in, so a restore
    //    doesn't fire them on every INSERT).
    if o.definitions && same_engine {
        for obj in &late {
            if cancelled() {
                return Err(CommandError::Cancelled);
            }
            progress(done, &label(obj), false);
            if let Some(def) = s.definition(obj).await? {
                begin(obj.schema(), &obj.kind, &obj.name)?;
                write(&end_block(&def))?;
                keep_code(&mut model_objects, obj, &def);
            }
            done += 1;
        }
    }
    // 5. Data, streamed through the driver's insert script. SQLite checks
    //    its keys (written inside CREATE TABLE) as rows go in: off while
    //    they do, or tables that reference each other can't be filled.
    let mut rows = 0u64;
    let data_unlock = if o.data && w.info().dialect == "sqlite" {
        let filled: Vec<TableSchema> = with_data.iter().filter_map(|&t| table_schema(t)).collect();
        unlock_references("sqlite", &filled, o.if_exists, |_| false)
    } else {
        (Vec::new(), Vec::new())
    };
    for stmt in &data_unlock.0 {
        write(&end_block(stmt))?;
    }
    if o.data {
        for obj in &with_data {
            if cancelled() {
                return Err(CommandError::Cancelled);
            }
            progress(done, &label(obj), true);
            let (before, after) = table_schema(obj)
                .map(|t| w.data_load_wrap(&t))
                .unwrap_or_default();
            if !before.is_empty() {
                write(&format!("{before}\n"))?;
            }
            let limit = o
                .data_limit
                .map_or(1_000_000_000, |l| l.min(u32::MAX as u64) as u32);
            let query = s.browse_query(obj, limit);
            let key = (obj.schema.clone(), obj.name.clone());
            let target = match (other_engine, table_schema(obj)) {
                (Some(_), Some(t)) => ObjectRef {
                    kind: kinds::TABLE.into(),
                    schema: t.schema.clone(),
                    name: t.name.clone(),
                },
                _ => (*obj).clone(),
            };
            // The target's columns with their types, as its engine spells
            // them.
            let target_types = table_schema(obj)
                .map(|t| {
                    typed_scripts::of_describe(
                        w.info().id,
                        t.columns
                            .iter()
                            .map(|c| (c.name.as_str(), c.data_type.as_str())),
                    )
                })
                .unwrap_or_default();
            // The target's vector columns, as its engine spells them.
            let vector_columns: HashSet<String> = table_schema(obj)
                .map(|t| {
                    t.columns
                        .iter()
                        .filter(|c| {
                            vectors::of_type(w.info().id, &c.data_type).is_some_and(|m| !m.sparse)
                        })
                        .map(|c| c.name.clone())
                        .collect()
                })
                .unwrap_or_default();
            let sink = Arc::new(Mutex::new(InsertSink {
                driver: w,
                target,
                rename: renames.get(&key).cloned().unwrap_or_default(),
                columns: Vec::new(),
                vector_columns,
                same_engine: other_engine.is_none().then_some(src_id),
                vectors: Vec::new(),
                target_types,
                types: Vec::new(),
                buf: Vec::new(),
                out: out.clone(),
                rows: 0,
            }));
            let mut result = QueryOutcome {
                sink: Some(RowSinkRef(sink.clone())),
                ..Default::default()
            };
            let run = tokio::select! {
                // Its cells whole, never cut for display.
                r = dbine_driver::whole_values(true, s.execute(&query, usize::MAX, &mut result)) => Some(r),
                _ = entry.cancel.notified() => None,
            };
            match run {
                None => return Err(CommandError::Cancelled),
                Some(Err(e)) => {
                    return Err(CommandError::Sql(format!("datos de {}: {e}", label(obj))))
                }
                Some(Ok(())) => {}
            }
            if let Some(e) = result.sink_error.take() {
                return Err(CommandError::Internal(e));
            }
            result.sink = None;
            let mut sink = sink.lock().expect("insert sink");
            sink.flush().map_err(io)?;
            rows += sink.rows;
            drop(sink);
            if !after.is_empty() {
                // In a batch of its own where the engine has batches: a row
                // that fails ends its batch, and what the wrap turned on
                // (SQL Server's IDENTITY_INSERT) must still go off, or the
                // next table's can't (issue #240).
                if !sep.is_empty() {
                    write(&format!("{sep}\n"))?;
                }
                write(&format!("{after}\n"))?;
            }
            write(&if sep.is_empty() {
                "\n".to_string()
            } else {
                format!("{sep}\n\n")
            })?;
            done += 1;
        }
    }
    for stmt in &data_unlock.1 {
        write(&end_block(stmt))?;
    }
    // 5b. Foreign keys, once the tables exist and the rows are in (a data
    //     load then can't trip over a missing parent row).
    if o.foreign_keys {
        for obj in &tables {
            progress(done, &label(obj), false);
            if let Some(t) = table_schema(obj).filter(|t| !t.foreign_keys.is_empty()) {
                let fk = w.table_ddl(
                    &t,
                    DdlParts {
                        foreign_keys: true,
                        ..Default::default()
                    },
                )?;
                if !fk.trim().is_empty() {
                    begin(t.schema.as_deref(), "foreign_key", &t.name)?;
                    write(&end_block(&fk))?;
                }
            }
            done += 1;
        }
    }
    // 6. Triggers.
    if o.definitions && same_engine {
        for obj in &triggers {
            if cancelled() {
                return Err(CommandError::Cancelled);
            }
            progress(done, &label(obj), false);
            if let Some(def) = s.definition(obj).await? {
                begin(obj.schema(), &obj.kind, &obj.name)?;
                write(&end_block(&def))?;
                keep_code(&mut model_objects, obj, &def);
            }
            done += 1;
        }
    }
    for stmt in &relock_at_end {
        write(&end_block(stmt))?;
    }
    // A folder: the model of what it holds, then everything into place.
    let mut files = None;
    if per_object {
        if cancelled() {
            return Err(CommandError::Cancelled);
        }
        let tables: Vec<TableSchema> = if o.create {
            tables.iter().filter_map(|&t| table_schema(t)).collect()
        } else {
            Vec::new()
        };
        let keys: Vec<ObjectKey> = tables
            .iter()
            .map(|t| ObjectKey {
                schema: t.schema.clone(),
                kind: t.kind.clone(),
                name: t.name.clone(),
            })
            .chain(model_objects.iter().map(|c| ObjectKey {
                schema: c.schema.clone(),
                kind: c.kind.clone(),
                name: c.name.clone(),
            }))
            .collect();
        let engine_version = if same_engine {
            s.server_version().await.ok().filter(|v| !v.is_empty())
        } else {
            None
        };
        let model = DbModel {
            driver: w.info().id.to_string(),
            tables,
            objects: std::mem::take(&mut model_objects),
            scope: None,
        };
        let mut snap = Snapshot::new(
            model,
            args.database.clone(),
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            env!("CARGO_PKG_VERSION"),
        );
        snap.engine_version = engine_version;
        snap.scope = Scope {
            schemas: Pick::All,
            kinds: Pick::All,
            objects: Pick::Only(keys),
        };
        snap.warnings = notes.clone();
        snap.managed = args.managed;
        let mut guard = out.lock().expect("script output");
        if let Out::Folder(f) = &mut *guard {
            let (written, kept) = f.commit(snap)?;
            files = Some(written);
            notes.extend(kept);
        }
    }
    progress(total, "", true);

    let out = Arc::try_unwrap(out)
        .map_err(|_| CommandError::Internal("script en uso".into()))?
        .into_inner()
        .expect("script output");
    let script = match out {
        Out::File(mut f) => {
            f.flush().map_err(io)?;
            None
        }
        Out::Mem(m) => Some(m),
        Out::Folder(_) => None,
    };
    Ok(GenerateResult {
        script,
        objects: args.objects.len(),
        rows,
        files,
        notes: if per_object { notes } else { Vec::new() },
    })
}

// -- run a script file ------------------------------------------------------------------

#[derive(Deserialize)]
pub struct RunFileArgs {
    pub run_id: String,
    pub connection_id: String,
    pub database: String,
    pub path: String,
    #[serde(default)]
    pub continue_on_error: bool,
}

#[derive(Serialize)]
pub struct RunFileResult {
    pub statements: u64,
    pub errors: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Clone, Serialize)]
struct RunProgress {
    id: String,
    statements: u64,
    bytes: u64,
    total_bytes: u64,
}

/// Chunks sent to the server at once (at statement boundaries).
const RUN_CHUNK: usize = 256 * 1024;

/// Run a script file in chunks: GO-batched engines split at `GO` lines,
/// Oracle at `/` lines, the others at lines ending a statement (`;`).
/// Each chunk goes to the driver's `execute`, which splits it further.
#[tauri::command(rename_all = "camelCase")]
pub async fn run_script_file(
    app: AppHandle,
    state: State<'_, AppState>,
    args: RunFileArgs,
) -> CommandResult<RunFileResult> {
    let started = std::time::Instant::now();
    let driver = driver_of(&state, &args.connection_id)?;
    let key = format!("run:{}", args.run_id);
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, false)
        .await?;
    let result = run_file(
        driver.as_ref(),
        &entry,
        &args.path,
        args.continue_on_error,
        |statements, bytes, total_bytes| {
            let _ = app.emit(
                "script-run-progress",
                RunProgress {
                    id: args.run_id.clone(),
                    statements,
                    bytes,
                    total_bytes,
                },
            );
        },
    )
    .await;
    state.sessions.remove(&key);
    let (statements, errors) = result?;
    Ok(RunFileResult {
        statements,
        errors,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// [`run_script_file`]'s work on `entry`'s session: the statements that
/// ran, and each error with the statement that failed. `progress` gets the
/// statements run, the bytes read and the file's size after each chunk.
///
/// A chunk stops at its first failing statement. When the driver says
/// where in the chunk that was (its error's offset, see
/// [`dbine_driver::ScriptError::offset`]), the error names that statement
/// and, continuing on errors, the rest of the chunk is sent again from the
/// statement after it (issue #346: the error named the chunk's first line,
/// and what followed the failing statement in its chunk never ran). On
/// PostgreSQL a chunk runs as one transaction: the statements before the
/// failing one, undone, are sent again too, as psql would have kept them.
/// A driver that doesn't say where: the chunk's first line, and the next
/// chunk. An error that ends the script (the connection is gone) stops it.
pub(crate) async fn run_file(
    driver: &dyn Driver,
    entry: &SessionEntry,
    path: &str,
    continue_on_error: bool,
    mut progress: impl FnMut(u64, u64, u64),
) -> CommandResult<(u64, Vec<String>)> {
    let go_batches = matches!(driver.info().dialect, "mssql" | "sybase");
    let file = std::fs::File::open(path)
        .map_err(|e| CommandError::BadRequest(format!("no se pudo abrir {path}: {e}")))?;
    let total_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
    let mut reader = BufReader::new(file);

    let mut errors = Vec::new();
    let mut statements = 0u64;
    let mut bytes = 0u64;
    let mut chunk = String::new();
    let mut line = String::new();
    let count = |text: &str| -> u64 {
        if go_batches {
            1
        } else {
            dbine_driver::sql::split_statements(text).len().max(1) as u64
        }
    };

    loop {
        line.clear();
        let n = tokio::task::block_in_place(|| reader.read_line(&mut line))
            .map_err(|e| CommandError::Internal(e.to_string()))?;
        let eof = n == 0;
        bytes += n as u64;
        if !eof {
            chunk.push_str(&line);
        }
        let t = line.trim();
        let boundary = eof
            || (go_batches && t.eq_ignore_ascii_case("go"))
            || t == "/"
            || (!go_batches && t.ends_with(';') && chunk.len() >= RUN_CHUNK);
        if boundary && !chunk.trim().is_empty() {
            if entry.cancelled.load(Ordering::SeqCst) {
                return Err(CommandError::Cancelled);
            }
            // The chunk, then what follows a statement of it that failed.
            let mut text = std::mem::take(&mut chunk);
            // Stop once `text` ran (what preceded a failure, sent again).
            let mut last = false;
            let stop = loop {
                let mut out = QueryOutcome::default();
                let run = {
                    let mut s = entry.session.lock().await;
                    tokio::select! {
                        r = s.execute(&text, 1, &mut out) => Some(r),
                        _ = entry.cancel.notified() => None,
                    }
                };
                let e = match run {
                    None => return Err(CommandError::Cancelled),
                    Some(Ok(())) => {
                        statements += count(&text);
                        break last;
                    }
                    Some(Err(_)) if entry.cancelled.load(Ordering::SeqCst) => {
                        return Err(CommandError::Cancelled)
                    }
                    Some(Err(e)) => e,
                };
                let failed = if go_batches {
                    None
                } else {
                    failed_statement(driver, entry, &text, &e).await
                };
                errors.push(format!(
                    "{} — {e}",
                    failed
                        .as_ref()
                        .map_or(text.as_str(), |f| f.statement.as_str())
                        .trim()
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect::<String>()
                ));
                let ends = !continue_on_error || e.ends_script();
                let Some(f) = failed.filter(|_| !e.ends_script()) else {
                    break ends;
                };
                if f.undone.is_empty() {
                    statements += f.before;
                }
                text = if ends { f.undone } else { f.undone + &f.rest };
                last = ends;
                if text.trim().is_empty() {
                    break ends;
                }
            };
            progress(statements, bytes, total_bytes);
            if stop {
                break;
            }
        }
        if eof {
            break;
        }
    }
    Ok((statements, errors))
}

/// The statement of a chunk that failed (see [`failed_statement`]).
struct Failed {
    /// How many statements of the chunk ran before it.
    before: u64,
    statement: String,
    /// The chunk after it, with the terminator in effect there.
    rest: String,
    /// The statements before it that its failure undid, to send again: a
    /// PostgreSQL text of several statements runs as one transaction.
    undone: String,
}

/// Which statement of `text` the error `e` of its run came from: the one
/// where the driver's offset falls, with the chunk split as the session
/// splits it. `None` when the driver didn't say where.
async fn failed_statement(
    driver: &dyn Driver,
    entry: &SessionEntry,
    text: &str,
    e: &dbine_driver::Error,
) -> Option<Failed> {
    let dbine_driver::Error::Statement(se) = e else {
        return None;
    };
    let offset = se.offset?;
    let (dialect, tx) = {
        let mut s = entry.session.lock().await;
        let dialect = s.effective_script_dialect().await.ok().flatten();
        // Only PostgreSQL's family undoes the rest of the text.
        let tx = if driver.info().dialect == "postgres" {
            s.transaction_state().await.ok().flatten()
        } else {
            None
        };
        (dialect.unwrap_or_else(|| driver.script_dialect()), tx)
    };
    let units = dbine_driver::sql::split_script(text, &dialect);
    // The last statement starting at or before it (its leading comments
    // belong to it).
    let i = units
        .iter()
        .rposition(|u| u.start <= offset)
        .unwrap_or_default();
    let unit = units.get(i)?;
    let rest = units
        .get(i + 1)
        .map(|next| {
            // A `DELIMITER //` (`SET TERM`, `--#SET TERMINATOR`) before
            // it still applies to what follows.
            let term = terminator_directive(text, &units, next.start);
            format!("{term}{}", &text[next.start..])
        })
        .unwrap_or_default();
    // A failed PostgreSQL text with no transaction left open undid what
    // ran since its last transaction statement (it ran as one).
    let undone = if tx == Some(dbine_driver::TxState::Idle) {
        let from = units[..i]
            .iter()
            .rposition(|u| controls_transaction(&u.text, &dialect))
            .map_or(0, |t| t + 1);
        units
            .get(from)
            .filter(|_| from < i)
            .map(|u| text[u.start..unit.start].to_string())
            .unwrap_or_default()
    } else {
        String::new()
    };
    Some(Failed {
        before: units[..i]
            .iter()
            .filter(|u| u.kind != dbine_driver::StatementKind::ClientCommand)
            .count() as u64,
        statement: unit.text.clone(),
        rest,
        undone,
    })
}

/// What sets the statement terminator last before `at` in `text` (split
/// into `units`): a `DELIMITER //` or `SET TERM ^ ;` client command, or a
/// `--#SET TERMINATOR @` comment line; with its line break, empty when
/// nothing does.
fn terminator_directive(text: &str, units: &[ScriptStatement], at: usize) -> String {
    let command = units
        .iter()
        .rev()
        .filter(|u| u.end <= at && u.kind == dbine_driver::StatementKind::ClientCommand)
        .find(|u| {
            let words: Vec<String> = u
                .text
                .split_whitespace()
                .take(2)
                .map(str::to_ascii_lowercase)
                .collect();
            matches!(words.as_slice(), [w, _] if w == "delimiter")
                || matches!(words.as_slice(), [s, t] if s == "set" && t == "term")
        })
        .map(|u| (u.start, u.text.as_str()));
    let comment = text[..at]
        .split_inclusive('\n')
        .scan(0, |start, l| {
            let here = *start;
            *start += l.len();
            Some((here, l.trim()))
        })
        .filter(|(_, l)| l.to_ascii_lowercase().starts_with("--#set terminator"))
        .last();
    match (command, comment) {
        (Some(a), Some(b)) => Some(if a.0 > b.0 { a.1 } else { b.1 }),
        (a, b) => a.or(b).map(|(_, t)| t),
    }
    .map(|t| format!("{t}\n"))
    .unwrap_or_default()
}

/// A statement that begins or ends a transaction (or a savepoint).
fn controls_transaction(stmt: &str, dialect: &dbine_driver::ScriptDialect) -> bool {
    matches!(
        dbine_driver::sql::leading_keyword(stmt, dialect).as_deref(),
        Some(
            "begin"
                | "start"
                | "commit"
                | "end"
                | "rollback"
                | "abort"
                | "savepoint"
                | "release"
                | "prepare"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{VectorElement, VectorMeta};
    use serde_json::json;

    /// The data script hands vectors to the driver as arrays: a column the
    /// source's driver marks (same engine), or one the target's table says
    /// is a vector (by its name there); the other cells as they came.
    #[test]
    fn data_scripts_get_vectors_as_arrays() {
        let sink = |vector_columns: &[&str], same_engine: Option<&'static str>| InsertSink {
            driver: dbine_drivers::find("postgres").unwrap(),
            target: ObjectRef {
                kind: kinds::TABLE.into(),
                schema: None,
                name: "t".into(),
            },
            rename: HashMap::from([("emb".to_string(), "embedding".to_string())]),
            columns: Vec::new(),
            vector_columns: vector_columns.iter().map(|c| c.to_string()).collect(),
            same_engine,
            vectors: Vec::new(),
            target_types: Vec::new(),
            types: Vec::new(),
            buf: Vec::new(),
            out: Arc::new(Mutex::new(Out::Mem(String::new()))),
            rows: 0,
        };
        let cols = [
            ResultColumn::new("id", "int4"),
            ResultColumn::new("emb", "vector")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F32)),
            ResultColumn::new("note", "text"),
        ];
        let typed = |s: &InsertSink| -> Vec<(String, String, Option<VectorMeta>)> {
            s.types
                .iter()
                .map(|c| (c.name.clone(), c.type_name.clone(), c.vector.clone()))
                .collect()
        };
        let mut same = sink(&[], Some("postgres"));
        same.begin(0, &cols).unwrap();
        assert_eq!(same.columns, ["id", "embedding", "note"]);
        assert_eq!(same.vectors, [false, true, false]);
        // The same engine with no table at hand: the result's types, renamed.
        let f32_2 = Some(VectorMeta::dense(Some(2), VectorElement::F32));
        assert_eq!(
            typed(&same),
            [
                ("id".into(), "int4".into(), None),
                ("embedding".into(), "vector".into(), f32_2.clone()),
                ("note".into(), "text".into(), None),
            ]
        );
        // Another engine: only what the target's table says, types too.
        let mut other = sink(&["embedding"], None);
        let f16_2 = Some(VectorMeta::dense(Some(2), VectorElement::F16));
        other.target_types = vec![
            ResultColumn::new("ID", "integer"),
            ResultColumn::new("embedding", "halfvec(2)")
                .with_vector(VectorMeta::dense(Some(2), VectorElement::F16)),
        ];
        other.begin(0, &cols).unwrap();
        assert_eq!(other.vectors, [false, true, false]);
        assert_eq!(
            typed(&other),
            [
                ("id".into(), "integer".into(), None),
                ("embedding".into(), "halfvec(2)".into(), f16_2),
                ("note".into(), String::new(), None),
            ]
        );
        let mut none = sink(&[], None);
        none.begin(0, &cols).unwrap();
        assert_eq!(none.vectors, [false, false, false]);
        // The rows reach the script with the vector as an array.
        same.row(0, &[json!(1), json!("[1,2.5]"), json!("[3]")])
            .unwrap();
        assert_eq!(
            vectors::script_rows(&same.vectors, same.buf.clone()),
            vec![vec![json!(1), json!([1.0, 2.5]), json!("[3]")]]
        );
        same.flush().unwrap();
        let Out::Mem(text) = &*same.out.lock().unwrap() else {
            panic!("in memory")
        };
        assert!(text.contains("INSERT"), "{text}");
        assert!(text.contains("2.5"), "{text}");
    }

    #[test]
    fn a_name_cannot_end_a_comment_line() {
        let c = format!(
            "-- {}",
            comment_text("db\nDROP TABLE t;\r\u{85}\u{2028}\u{2029}x")
        );
        assert_eq!(c, "-- db?DROP TABLE t;????x");
    }

    fn obj(kind: &str, schema: &str, name: &str) -> ObjectRef {
        ObjectRef {
            kind: kind.into(),
            schema: Some(schema.into()),
            name: name.into(),
        }
    }

    #[test]
    fn data_goes_out_only_for_the_picked_tables() {
        let (a, b, c) = (
            obj(kinds::TABLE, "dbo", "a"),
            obj(kinds::TABLE, "dbo", "b"),
            obj(kinds::COLLECTION, "dbo", "c"),
        );
        let tables = vec![&a, &b, &c];
        let names = |v: Vec<&ObjectRef>| v.iter().map(|o| o.name.clone()).collect::<Vec<_>>();
        // None: every table, as before.
        assert_eq!(names(data_tables(&tables, None)), ["a", "b", "c"]);
        // A subset, in the order of `tables`; one that isn't selected is ignored.
        let picked = vec![
            c.clone(),
            a.clone(),
            obj(kinds::TABLE, "dbo", "not_selected"),
        ];
        assert_eq!(names(data_tables(&tables, Some(&picked))), ["a", "c"]);
        // Kind and schema count; an empty schema is no schema.
        let picked = vec![
            obj(kinds::VIEW, "dbo", "a"),
            obj(kinds::TABLE, "other", "b"),
        ];
        assert!(data_tables(&tables, Some(&picked)).is_empty());
        let bare = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: "t".into(),
        };
        let empty_schema = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: Some(String::new()),
            name: "t".into(),
        };
        assert_eq!(data_tables(&[&bare], Some(&[empty_schema])).len(), 1);
        // Picked, but none of them: no data at all.
        assert!(data_tables(&tables, Some(&[])).is_empty());
    }

    #[test]
    fn streams_drop_and_tdengine_quotes() {
        let td = dbine_drivers::find("tdengine").unwrap();
        // TDengine: backticks, and a stream is never qualified with its database.
        assert_eq!(
            drop_other(td.as_ref(), &obj(kinds::STREAM, "db", "s1"), true).as_deref(),
            Some("DROP STREAM IF EXISTS `s1`;")
        );
        assert_eq!(
            drop_other(td.as_ref(), &obj(kinds::VIEW, "db", "v"), false).as_deref(),
            Some("DROP VIEW `db`.`v`;")
        );
    }

    /// `name` (in `schema`) with an `id` key and, for each `(key, column,
    /// referenced table)`, a column referencing that table's `id`.
    fn keyed(schema: Option<&str>, name: &str, fks: &[(&str, &str, &str)]) -> TableSchema {
        let column = |name: &str| dbine_driver::ColumnDef {
            name: name.into(),
            data_type: "integer".into(),
            nullable: name != "id",
            ..Default::default()
        };
        TableSchema {
            kind: kinds::TABLE.into(),
            schema: schema.map(str::to_string),
            name: name.into(),
            columns: std::iter::once("id")
                .chain(fks.iter().map(|f| f.1))
                .map(column)
                .collect(),
            primary_key: Some(dbine_driver::KeyDef {
                name: Some(format!("{name}_pk")),
                columns: vec!["id".into()],
            }),
            foreign_keys: fks
                .iter()
                .map(|(key, col, to)| dbine_driver::ForeignKeyDef {
                    name: Some(key.to_string()),
                    columns: vec![col.to_string()],
                    ref_schema: schema.map(str::to_string),
                    ref_table: to.to_string(),
                    ref_columns: vec!["id".into()],
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Tables referencing others, themselves and each other (a cycle).
    fn referencing(schema: Option<&str>) -> Vec<TableSchema> {
        vec![
            keyed(
                schema,
                "a_child",
                &[("a_child_fk", "parent_id", "b_parent")],
            ),
            keyed(schema, "b_parent", &[]),
            keyed(schema, "c_self", &[("c_self_fk", "boss_id", "c_self")]),
            keyed(schema, "d_x", &[("d_x_fk", "y_id", "e_y")]),
            keyed(schema, "e_y", &[("e_y_fk", "x_id", "d_x")]),
        ]
    }

    #[test]
    fn tables_go_after_the_tables_they_reference() {
        let tables = referencing(Some("public"));
        let objs: Vec<ObjectRef> = tables
            .iter()
            .map(|t| obj(kinds::TABLE, "public", &t.name))
            .collect();
        let refs: Vec<&ObjectRef> = objs.iter().collect();
        let names = |v: Vec<&ObjectRef>| v.iter().map(|o| o.name.clone()).collect::<Vec<_>>();
        let find = |o: &ObjectRef| tables.iter().find(|t| t.name == o.name);
        // The parent first; the cycle in its own order.
        assert_eq!(
            names(by_references(&refs, find)),
            ["b_parent", "a_child", "c_self", "d_x", "e_y"]
        );
        // A chain listed backwards, with names in another case and a key
        // without a schema.
        let mut chain = [
            keyed(Some("public"), "t3", &[("k3", "p", "T2")]),
            keyed(Some("public"), "t2", &[("k2", "p", "t1")]),
            keyed(Some("public"), "t1", &[]),
        ];
        chain[1].foreign_keys[0].ref_schema = None;
        let objs: Vec<ObjectRef> = chain
            .iter()
            .map(|t| obj(kinds::TABLE, "public", &t.name))
            .collect();
        let refs: Vec<&ObjectRef> = objs.iter().collect();
        let find = |o: &ObjectRef| chain.iter().find(|t| t.name == o.name);
        assert_eq!(names(by_references(&refs, find)), ["t1", "t2", "t3"]);
        // Another schema's same-named table is another table.
        let mut other = [
            keyed(Some("a"), "t", &[("k", "p", "t")]),
            keyed(Some("b"), "t", &[]),
        ];
        other[0].foreign_keys[0].ref_schema = Some("b".into());
        let objs = [obj(kinds::TABLE, "a", "t"), obj(kinds::TABLE, "b", "t")];
        let refs: Vec<&ObjectRef> = objs.iter().collect();
        let find = |o: &ObjectRef| other.iter().find(|t| t.schema == o.schema);
        let order: Vec<_> = by_references(&refs, find)
            .iter()
            .map(|o| o.schema.clone().unwrap())
            .collect();
        assert_eq!(order, ["b", "a"]);
    }

    /// A database whose tables and code are given.
    struct Catalog {
        tables: Vec<TableSchema>,
        /// Definitions by name.
        code: HashMap<String, String>,
        /// Rows by table name, read with `SELECT * FROM <name>`.
        data: HashMap<String, Vec<Vec<Value>>>,
    }

    #[dbine_driver::async_trait]
    impl dbine_driver::Session for Catalog {
        async fn server_version(&mut self) -> dbine_driver::Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> dbine_driver::Result<Vec<String>> {
            Ok(Vec::new())
        }
        async fn list_objects(&mut self) -> dbine_driver::Result<Vec<dbine_driver::DbObject>> {
            Ok(Vec::new())
        }
        async fn columns(
            &mut self,
            _: &ObjectRef,
        ) -> dbine_driver::Result<Vec<dbine_driver::ColumnInfo>> {
            Ok(Vec::new())
        }
        async fn definition(&mut self, o: &ObjectRef) -> dbine_driver::Result<Option<String>> {
            Ok(self.code.get(&o.name).cloned())
        }
        fn browse_query(&self, o: &ObjectRef, _: u32) -> String {
            format!("SELECT * FROM {}", o.name)
        }
        async fn execute(
            &mut self,
            sql: &str,
            max_rows: usize,
            out: &mut QueryOutcome,
        ) -> dbine_driver::Result<()> {
            let name = sql.strip_prefix("SELECT * FROM ").unwrap_or_default();
            if let Some(t) = self.tables.iter().find(|t| t.name == name) {
                out.begin_result(
                    t.columns
                        .iter()
                        .map(|c| ResultColumn::new(c.name.clone(), c.data_type.clone()))
                        .collect(),
                );
                for r in self.data.get(name).cloned().unwrap_or_default() {
                    out.push_row(r, max_rows);
                }
            }
            Ok(())
        }
        async fn database_schema(&mut self) -> dbine_driver::Result<Vec<TableSchema>> {
            Ok(self.tables.clone())
        }
    }

    /// The structure-only copy the Backups view makes (`backup::make_copy`)
    /// of `tables` and `code` (kind, name, definition), on `driver`.
    async fn structure_copy(
        driver: &str,
        schema: Option<&str>,
        tables: Vec<TableSchema>,
        code: &[(&str, &str, &str)],
    ) -> String {
        copy(driver, schema, tables, code, HashMap::new()).await
    }

    /// [`structure_copy`] with rows too (`data`, by table name).
    async fn copy(
        driver: &str,
        schema: Option<&str>,
        tables: Vec<TableSchema>,
        code: &[(&str, &str, &str)],
        data: HashMap<String, Vec<Vec<Value>>>,
    ) -> String {
        let with_data = !data.is_empty();
        let mut objects: Vec<ObjectRef> = tables
            .iter()
            .map(|t| ObjectRef {
                kind: kinds::TABLE.into(),
                schema: schema.map(str::to_string),
                name: t.name.clone(),
            })
            .chain(code.iter().map(|(kind, name, _)| ObjectRef {
                kind: kind.to_string(),
                schema: schema.map(str::to_string),
                name: name.to_string(),
            }))
            .collect();
        // As the explorer lists them.
        objects.sort_by(|a, b| a.name.cmp(&b.name));
        let entry = Arc::new(crate::state::SessionEntry {
            connection_id: "c".into(),
            database: "db".into(),
            session: tokio::sync::Mutex::new(Box::new(Catalog {
                tables,
                code: code
                    .iter()
                    .map(|(_, name, def)| (name.to_string(), def.to_string()))
                    .collect(),
                data,
            })),
            cancel: tokio::sync::Notify::new(),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            interrupter: None,
            autocommit: std::sync::atomic::AtomicBool::new(true),
            switched_to: std::sync::Mutex::new(None),
            process_id: Default::default(),
        });
        let args = GenerateArgs {
            script_id: "copy".into(),
            connection_id: "c".into(),
            database: "db".into(),
            objects,
            options: ScriptOptions {
                drop: true,
                if_exists: true,
                create: true,
                indexes: true,
                foreign_keys: true,
                definitions: true,
                data: with_data,
                data_limit: None,
            },
            path: None,
            target_driver: None,
            data_tables: None,
            per_object: false,
            managed: false,
        };
        let driver = dbine_drivers::find(driver).unwrap();
        generate(None, driver, &entry, &args)
            .await
            .unwrap()
            .script
            .unwrap()
    }

    // -- one file per object ----------------------------------------------------------

    #[test]
    fn object_paths_are_safe_and_unique() {
        let mut t = HashSet::new();
        assert_eq!(
            object_path(Some("dbo"), "table", "a/b", "sql", &mut t),
            "dbo/table/a_b.sql"
        );
        assert_eq!(
            object_path(Some("dbo"), "table", "CON", "sql", &mut t),
            "dbo/table/_CON.sql"
        );
        assert_eq!(
            object_path(Some("dbo"), "table", "com1.x", "sql", &mut t),
            "dbo/table/_com1.x.sql"
        );
        assert_eq!(
            object_path(Some("dbo"), "table", "COM10", "sql", &mut t),
            "dbo/table/COM10.sql"
        );
        assert_eq!(object_path(None, "view", "..", "sql", &mut t), "view/_.sql");
        assert_eq!(
            object_path(Some("a:b"), "table", "x", "sql", &mut t),
            "a_b/table/x.sql"
        );
        assert_eq!(
            object_path(Some(".."), "..", "../../etc/passwd", "sql", &mut t),
            "_/_/_.._etc_passwd.sql"
        );
        assert_eq!(
            object_path(Some("dbo"), "table", "Users", "sql", &mut t),
            "dbo/table/Users.sql"
        );
        assert_eq!(
            object_path(Some("dbo"), "table", "users", "sql", &mut t),
            "dbo/table/users~2.sql"
        );
        assert_eq!(
            object_path(Some("dbo"), "table", "USERS", "sql", &mut t),
            "dbo/table/USERS~3.sql"
        );
        // Every name Windows keeps for a device, and stems that end in a
        // space or a dot before the extension.
        for (name, want) in [
            ("COM0", "_COM0"),
            ("lpt0", "_lpt0"),
            ("CONIN$", "_CONIN$"),
            ("conout$.x", "_conout$.x"),
            ("COM¹", "_COM¹"),
            ("lpt³.y", "_lpt³.y"),
            ("NUL .x", "_NUL .x"),
            ("aux..x", "_aux..x"),
            ("COM10", "COM10"),
            ("CONSOLE", "CONSOLE"),
        ] {
            assert_eq!(path_segment(name), want, "{name}");
        }
        // No segment starts or ends with a space or a dot, also after the cut.
        for (name, want) in [(". a", "a"), ("a .", "a"), (" .a. ", "a"), ("..", "_")] {
            assert_eq!(path_segment(name), want, "{name:?}");
        }
        let cut = path_segment(&format!("{} b", "a".repeat(119)));
        assert_eq!(cut, "a".repeat(119), "the cut left no trailing space");
        let long = object_path(Some("s"), "table", &"ñ".repeat(200), "sql", &mut t);
        assert!(long.rsplit('/').next().unwrap().len() <= 124, "{long}");
        for p in t {
            assert!(
                dbine_schema::snapshot::relative_path_ok(&p),
                "a path the model accepts: {p}"
            );
        }
        assert_eq!(script_extension(Language::Sql), "sql");
        assert_eq!(script_extension(Language::Json), "js");
        assert_eq!(script_extension(Language::Redis), "txt");
    }

    /// A temporary folder, removed when the test ends (also on a failure).
    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let d = std::env::temp_dir().join(format!("dbine-{tag}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&d).unwrap();
            TempDir(d)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// No `.dbine-new` file anywhere under `dir`.
    fn no_temp_files(dir: &Path) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().all(|e| {
            let p = e.path();
            if p.is_dir() {
                no_temp_files(&p)
            } else {
                !p.to_string_lossy().ends_with(NEW_SUFFIX)
            }
        })
    }

    /// customers, and orders with a key to it.
    fn shop_tables(schema: Option<&str>) -> Vec<TableSchema> {
        vec![
            keyed(schema, "customers", &[]),
            keyed(
                schema,
                "orders",
                &[("orders_fk", "customer_id", "customers")],
            ),
        ]
    }

    fn folder_options() -> ScriptOptions {
        ScriptOptions {
            if_exists: true,
            create: true,
            indexes: true,
            foreign_keys: true,
            definitions: true,
            ..Default::default()
        }
    }

    /// `copy`'s catalog, generated one file per object into `dir`.
    async fn folder_run(
        driver: &str,
        schema: Option<&str>,
        tables: Vec<TableSchema>,
        code: &[(&str, &str, &str)],
        dir: &Path,
        options: ScriptOptions,
        cancelled: bool,
    ) -> CommandResult<GenerateResult> {
        folder_run_as(driver, schema, tables, code, dir, options, cancelled, false).await
    }

    /// [`folder_run`] from a connection that is (`managed`) or isn't one of
    /// the company's.
    #[allow(clippy::too_many_arguments)]
    async fn folder_run_as(
        driver: &str,
        schema: Option<&str>,
        tables: Vec<TableSchema>,
        code: &[(&str, &str, &str)],
        dir: &Path,
        options: ScriptOptions,
        cancelled: bool,
        managed: bool,
    ) -> CommandResult<GenerateResult> {
        let of = |kind: &str, name: &str| ObjectRef {
            kind: kind.into(),
            schema: schema.map(str::to_string),
            name: name.into(),
        };
        let mut objects: Vec<ObjectRef> = tables
            .iter()
            .map(|t| of(kinds::TABLE, &t.name))
            .chain(code.iter().map(|(kind, name, _)| of(kind, name)))
            .collect();
        objects.sort_by(|a, b| a.name.cmp(&b.name));
        let entry = Arc::new(crate::state::SessionEntry {
            connection_id: "c".into(),
            database: "db".into(),
            session: tokio::sync::Mutex::new(Box::new(Catalog {
                tables,
                code: code
                    .iter()
                    .map(|(_, name, def)| (name.to_string(), def.to_string()))
                    .collect(),
                data: HashMap::new(),
            })),
            cancel: tokio::sync::Notify::new(),
            cancelled: std::sync::atomic::AtomicBool::new(cancelled),
            interrupter: None,
            autocommit: std::sync::atomic::AtomicBool::new(true),
            switched_to: std::sync::Mutex::new(None),
            process_id: Default::default(),
        });
        let args = GenerateArgs {
            script_id: "folder".into(),
            connection_id: "c".into(),
            database: "db".into(),
            objects,
            options,
            path: Some(dir.to_string_lossy().into_owned()),
            target_driver: None,
            data_tables: None,
            per_object: true,
            managed,
        };
        generate(None, dbine_drivers::find(driver).unwrap(), &entry, &args).await
    }

    async fn per_object(
        driver: &str,
        schema: Option<&str>,
        tables: Vec<TableSchema>,
        code: &[(&str, &str, &str)],
        dir: &Path,
    ) -> CommandResult<GenerateResult> {
        folder_run(driver, schema, tables, code, dir, folder_options(), false).await
    }

    fn key(schema: &str, kind: &str, name: &str) -> ObjectKey {
        ObjectKey {
            schema: Some(schema.into()),
            kind: kind.into(),
            name: name.into(),
        }
    }

    #[tokio::test]
    async fn per_object_files_follow_the_run_order() {
        let dir = TempDir::new("p07-order");
        let r = per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[
                ("view", "v_orders", "CREATE VIEW ventas.v_orders AS SELECT 1"),
                (
                    "trigger",
                    "trg",
                    "CREATE TRIGGER trg AFTER INSERT ON ventas.orders FOR EACH ROW EXECUTE FUNCTION f()",
                ),
            ],
            &dir.0,
        )
        .await
        .unwrap();
        let snap = Snapshot::read(&dir.0.join(FOLDER_MODEL)).unwrap();
        let paths: Vec<&str> = snap.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "ventas/schema/ventas.sql",
                "ventas/table/customers.sql",
                "ventas/table/orders.sql",
                "ventas/view/v_orders.sql",
                "ventas/foreign_key/orders.sql",
                "ventas/trigger/trg.sql"
            ]
        );
        assert_eq!(r.files, Some(6));
        assert_eq!(
            std::fs::read_to_string(dir.0.join(RUN_ORDER)).unwrap(),
            paths.join("\n") + "\n"
        );
        for f in &snap.files {
            assert_eq!(
                f.sha256,
                content_hash(&std::fs::read(dir.0.join(&f.path)).unwrap())
            );
        }
        let orders = std::fs::read_to_string(dir.0.join("ventas/table/orders.sql")).unwrap();
        assert!(orders.contains("CREATE TABLE"), "{orders}");
        assert!(
            !orders.contains("FOREIGN KEY") && !orders.contains("-- DBine"),
            "keys go after every table, and no header: {orders}"
        );
        assert!(
            std::fs::read_to_string(dir.0.join("ventas/foreign_key/orders.sql"))
                .unwrap()
                .contains("FOREIGN KEY")
        );
        assert_eq!(snap.model.tables.len(), 2);
        assert_eq!(snap.model.objects.len(), 2);
        assert_eq!(snap.driver, "postgres");
        assert_eq!(
            snap.scope.objects,
            Pick::Only(vec![
                key("ventas", "table", "customers"),
                key("ventas", "table", "orders"),
                key("ventas", "trigger", "trg"),
                key("ventas", "view", "v_orders"),
            ])
        );
        assert!(no_temp_files(&dir.0));
        // Regenerated from the same database: the same scripts, byte for byte.
        let before: Vec<Vec<u8>> = snap
            .files
            .iter()
            .map(|f| std::fs::read(dir.0.join(&f.path)).unwrap())
            .collect();
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[
                ("view", "v_orders", "CREATE VIEW ventas.v_orders AS SELECT 1"),
                (
                    "trigger",
                    "trg",
                    "CREATE TRIGGER trg AFTER INSERT ON ventas.orders FOR EACH ROW EXECUTE FUNCTION f()",
                ),
            ],
            &dir.0,
        )
        .await
        .unwrap();
        let after: Vec<Vec<u8>> = snap
            .files
            .iter()
            .map(|f| std::fs::read(dir.0.join(&f.path)).unwrap())
            .collect();
        assert_eq!(before, after);
    }

    #[tokio::test]
    async fn per_object_regeneration_touches_only_its_own_files() {
        let dir = TempDir::new("p07-regen");
        let view = [(
            "view",
            "v_orders",
            "CREATE VIEW ventas.v_orders AS SELECT 1",
        )];
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &view,
            &dir.0,
        )
        .await
        .unwrap();
        assert!(dir.0.join("ventas/view/v_orders.sql").exists());
        std::fs::write(dir.0.join("LEEME.md"), "mío").unwrap();
        // Again without the view: its file goes, the user's file stays.
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
        )
        .await
        .unwrap();
        assert!(!dir.0.join("ventas/view/v_orders.sql").exists());
        assert!(dir.0.join("ventas/table/orders.sql").exists());
        assert_eq!(
            std::fs::read_to_string(dir.0.join("LEEME.md")).unwrap(),
            "mío"
        );
        // A hand-made file where DBine would write: refused, nothing renamed.
        std::fs::create_dir_all(dir.0.join("ventas/view")).unwrap();
        std::fs::write(dir.0.join("ventas/view/v_orders.sql"), "-- a mano").unwrap();
        let model_before = std::fs::read(dir.0.join(FOLDER_MODEL)).unwrap();
        let e = per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &view,
            &dir.0,
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("no lo escribió DBine"), "{e}");
        assert_eq!(
            std::fs::read_to_string(dir.0.join("ventas/view/v_orders.sql")).unwrap(),
            "-- a mano"
        );
        assert_eq!(
            std::fs::read(dir.0.join(FOLDER_MODEL)).unwrap(),
            model_before
        );
        assert!(no_temp_files(&dir.0));
        // A folder that isn't DBine's is refused, and so is one whose model
        // isn't readable.
        let other = TempDir::new("p07-other");
        std::fs::write(other.0.join("x.txt"), "x").unwrap();
        let e = per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &other.0,
        )
        .await
        .unwrap_err();
        assert!(
            e.to_string()
                .contains("no es una carpeta de scripts de DBine"),
            "{e}"
        );
        assert_eq!(std::fs::read_dir(&other.0).unwrap().count(), 1);
        std::fs::write(other.0.join(FOLDER_MODEL), "{}").unwrap();
        assert!(per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &other.0
        )
        .await
        .is_err());
        // DROP or data: refused.
        let drop = TempDir::new("p07-drop");
        for options in [
            ScriptOptions {
                drop: true,
                ..folder_options()
            },
            ScriptOptions {
                data: true,
                ..folder_options()
            },
        ] {
            let e = folder_run(
                "postgres",
                Some("ventas"),
                shop_tables(Some("ventas")),
                &[],
                &drop.0,
                options,
                false,
            )
            .await
            .unwrap_err();
            assert!(e.to_string().contains("Un archivo por objeto"), "{e}");
        }
        assert_eq!(std::fs::read_dir(&drop.0).unwrap().count(), 0);
    }

    /// A model that lists a path through a link out of the folder: nothing
    /// outside is deleted.
    #[cfg(unix)]
    #[tokio::test]
    async fn per_object_never_deletes_outside_the_folder() {
        let dir = TempDir::new("p07-link");
        let outside = TempDir::new("p07-outside");
        std::fs::write(outside.0.join("keep.sql"), "mine").unwrap();
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
        )
        .await
        .unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("fuera")).unwrap();
        let mut snap = Snapshot::read(&dir.0.join(FOLDER_MODEL)).unwrap();
        snap.files.push(FileEntry {
            path: "fuera/keep.sql".into(),
            sha256: content_hash(b"mine"),
            order: 99,
            object: None,
        });
        std::fs::write(dir.0.join(FOLDER_MODEL), snap.to_json()).unwrap();
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(outside.0.join("keep.sql")).unwrap(),
            "mine"
        );
    }

    /// A link planted where DBine writes a script's temporary file, even a
    /// dangling one, is replaced, never written through.
    #[cfg(unix)]
    #[tokio::test]
    async fn per_object_never_writes_through_a_link() {
        let dir = TempDir::new("p07-dangling");
        let outside = TempDir::new("p07-target");
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
        )
        .await
        .unwrap();
        let target = outside.0.join("zshenv");
        for name in ["customers.sql.dbine-new", "orders.sql.dbine-new"] {
            std::os::unix::fs::symlink(&target, dir.0.join("ventas/table").join(name)).unwrap();
        }
        std::os::unix::fs::symlink(
            &target,
            dir.0.join(format!(
                "model.dbine-schema.json.tmp-{}",
                std::process::id()
            )),
        )
        .unwrap();
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
        )
        .await
        .unwrap();
        assert!(!target.exists(), "nothing was written outside the folder");
        let written = dir.0.join("ventas/table/customers.sql");
        assert!(written.symlink_metadata().unwrap().is_file());
        assert!(std::fs::read_to_string(written)
            .unwrap()
            .contains("CREATE TABLE"));
        assert!(no_temp_files(&dir.0));
    }

    /// The previous model is a file anyone can edit: what it lists is
    /// deleted only when it has the shape of DBine's scripts and the content
    /// DBine wrote. The rest is kept and said.
    #[tokio::test]
    async fn per_object_keeps_what_it_did_not_write() {
        let dir = TempDir::new("p07-keep");
        let views = [
            ("view", "v_old", "CREATE VIEW ventas.v_old AS SELECT 1"),
            ("view", "v_gone", "CREATE VIEW ventas.v_gone AS SELECT 2"),
        ];
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &views,
            &dir.0,
        )
        .await
        .unwrap();
        // v_old edited by hand; a README and git's index listed as if DBine's.
        std::fs::write(dir.0.join("ventas/view/v_old.sql"), "-- mío\n").unwrap();
        std::fs::create_dir_all(dir.0.join(".git")).unwrap();
        std::fs::write(dir.0.join(".git/index"), "DIRC").unwrap();
        std::fs::write(dir.0.join("README.md"), "léeme").unwrap();
        let mut model = Snapshot::read(&dir.0.join(FOLDER_MODEL)).unwrap();
        for (path, text) in [
            (".git/index", &b"DIRC"[..]),
            ("README.md", "léeme".as_bytes()),
        ] {
            model.files.push(FileEntry {
                path: path.into(),
                sha256: content_hash(text),
                order: model.files.len() as u32 + 1,
                object: None,
            });
        }
        std::fs::write(dir.0.join(FOLDER_MODEL), model.to_json()).unwrap();
        let r = per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
        )
        .await
        .unwrap();
        assert!(
            !dir.0.join("ventas/view/v_gone.sql").exists(),
            "unchanged and stale: deleted"
        );
        assert_eq!(
            std::fs::read_to_string(dir.0.join("ventas/view/v_old.sql")).unwrap(),
            "-- mío\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.0.join(".git/index")).unwrap(),
            "DIRC"
        );
        assert_eq!(
            std::fs::read_to_string(dir.0.join("README.md")).unwrap(),
            "léeme"
        );
        for kept in ["ventas/view/v_old.sql", ".git/index", "README.md"] {
            assert!(
                r.notes
                    .iter()
                    .any(|n| n.starts_with(&format!("{kept}: se dejó"))),
                "{kept}: {:?}",
                r.notes
            );
        }
        assert!(generated_shape("ventas/view/v_gone.sql") && generated_shape("view/v.sql"));
        for not in [
            ".git/index",
            "README.md",
            "a/b/c/d.sql",
            "ventas/view/ v.sql",
            "ventas/view/v.exe",
            "x/.sql",
        ] {
            assert!(!generated_shape(not), "{not}");
        }
    }

    /// A folder generated from one of the company's connections says so in
    /// its model, so its AI rule follows the files.
    #[tokio::test]
    async fn a_company_connections_folder_is_managed() {
        let dir = TempDir::new("p07-managed");
        folder_run_as(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &dir.0,
            folder_options(),
            false,
            true,
        )
        .await
        .unwrap();
        assert!(Snapshot::read(&dir.0.join(FOLDER_MODEL)).unwrap().managed);
        let plain = TempDir::new("p07-plain");
        per_object(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[],
            &plain.0,
        )
        .await
        .unwrap();
        assert!(!Snapshot::read(&plain.0.join(FOLDER_MODEL)).unwrap().managed);
        // The flag comes from the saved connection, never from the caller.
        let store = dbine_core::StateStore::open_in_memory().unwrap();
        store
            .set_managed_connections(&[dbine_core::SavedConnection {
                id: "ent-x".into(),
                name: "empresa".into(),
                color: None,
                config: dbine_driver::ConnectionConfig {
                    driver: "postgres".into(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            }])
            .unwrap();
        let args = |id: &str| -> GenerateArgs {
            serde_json::from_value(json!({
                "script_id": "s", "connection_id": id, "database": "db", "objects": [],
                "options": {}, "path": "/x", "per_object": true, "managed": true
            }))
            .unwrap()
        };
        assert!(!args("ent-x").managed, "the caller can't say it");
        assert!(with_company_flag(&store, args("ent-x")).unwrap().managed);
        assert!(!with_company_flag(&store, args("other")).unwrap().managed);
    }

    #[tokio::test]
    async fn per_object_cancel_leaves_nothing() {
        let dir = TempDir::new("p07-cancel");
        let e = folder_run(
            "postgres",
            Some("ventas"),
            shop_tables(Some("ventas")),
            &[(
                "view",
                "v_orders",
                "CREATE VIEW ventas.v_orders AS SELECT 1",
            )],
            &dir.0,
            folder_options(),
            true,
        )
        .await
        .unwrap_err();
        assert!(matches!(e, CommandError::Cancelled), "{e}");
        assert!(no_temp_files(&dir.0) && !dir.0.join(FOLDER_MODEL).exists());
        assert_eq!(
            std::fs::read_dir(&dir.0).unwrap().count(),
            0,
            "no folders left"
        );
    }

    /// SQLite end to end: the folder's model against `load_model` of the
    /// same database compares equal.
    #[tokio::test]
    async fn per_object_folder_compares_equal_to_its_database() {
        use crate::commands::compare::{self, LoadArgs};
        use dbine_schema::compare::{CompareOptions, Status};
        let dir = TempDir::new("p07-sqlite");
        let file = dir.0.join("shop.sqlite");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(
                "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, email TEXT UNIQUE, CHECK (length(name) > 0));
                 CREATE TABLE \"orders<x>\" (id INTEGER PRIMARY KEY, customer_id INTEGER NOT NULL REFERENCES customers(id) ON DELETE CASCADE, total REAL DEFAULT 0);
                 CREATE INDEX ix_orders_customer ON \"orders<x>\" (customer_id);
                 CREATE VIEW big_customers AS SELECT c.name FROM customers c JOIN \"orders<x>\" o ON o.customer_id = c.id WHERE o.total > 100;
                 CREATE TRIGGER trg_customers AFTER INSERT ON customers BEGIN SELECT 1; END;",
            )
            .unwrap();
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        state
            .store
            .save_connection(&dbine_core::SavedConnection {
                id: "s".into(),
                name: "tienda".into(),
                color: None,
                config: dbine_driver::ConnectionConfig {
                    driver: "sqlite".into(),
                    host: file.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        let entry = state
            .dedicated_session("script:p07", "s", "main", true)
            .await
            .unwrap();
        let objects: Vec<ObjectRef> = entry
            .session
            .lock()
            .await
            .list_objects()
            .await
            .unwrap()
            .into_iter()
            .filter(|o| matches!(o.kind.as_str(), "table" | "view" | "trigger"))
            .map(|o| ObjectRef {
                kind: o.kind,
                schema: o.schema,
                name: o.name,
            })
            .collect();
        assert_eq!(objects.len(), 4, "{objects:?}");
        let out = dir.0.join("carpeta");
        let args = GenerateArgs {
            script_id: "p07".into(),
            connection_id: "s".into(),
            database: "main".into(),
            objects,
            options: folder_options(),
            path: Some(out.to_string_lossy().into_owned()),
            target_driver: None,
            data_tables: None,
            per_object: true,
            managed: false,
        };
        let driver = crate::commands::schema::driver_of(&state, "s").unwrap();
        let r = generate(None, driver, &entry, &args).await.unwrap();
        state.sessions.remove("script:p07");
        assert_eq!(
            r.files,
            Some(4),
            "two tables, a view, a trigger: {:?}",
            r.notes
        );
        let folder = Snapshot::read(&out.join(FOLDER_MODEL))
            .unwrap()
            .into_model();
        let live = compare::load_model(
            &state,
            LoadArgs {
                connection_id: "s".into(),
                database: "main".into(),
                schemas: vec![],
            },
        )
        .await
        .unwrap()
        .model;
        let res = dbine_schema::compare::compare(&folder, &live, &CompareOptions::default());
        assert_eq!(res.tables.len(), 2);
        assert_eq!(res.objects.len(), 2);
        assert!(
            res.tables.iter().all(|t| t.status == Status::Equal)
                && res.objects.iter().all(|o| o.status == Status::Equal),
            "{res:#?}"
        );
    }

    /// Where the first line that starts with `start` and has `has` is.
    fn at(script: &str, start: &str, has: &str) -> usize {
        let mut pos = 0;
        for line in script.split_inclusive('\n') {
            if line.trim_start().starts_with(start) && line.contains(has) {
                return pos;
            }
            pos += line.len();
        }
        panic!("no line {start}…{has} in:\n{script}")
    }

    /// Where the last line that starts with `start` is.
    fn last(script: &str, start: &str) -> usize {
        let mut found = None;
        let mut pos = 0;
        for line in script.split_inclusive('\n') {
            if line.trim_start().starts_with(start) {
                found = Some(pos);
            }
            pos += line.len();
        }
        found.unwrap_or_else(|| panic!("no line {start}… in:\n{script}"))
    }

    /// Issue #240: a structure copy restored over a database that has its
    /// tables stopped at the first table another one referenced, and on
    /// PostgreSQL its triggers' DROP was a syntax error and its tables came
    /// before the types they use.
    #[tokio::test]
    async fn a_postgres_copy_drops_and_creates_in_an_order_that_works() {
        let s = structure_copy(
            "postgres",
            Some("public"),
            referencing(Some("public")),
            &[
                (kinds::TYPE, "mood", "CREATE TYPE \"public\".\"mood\" AS ENUM ('a');"),
                (
                    kinds::FUNCTION,
                    "f",
                    "CREATE OR REPLACE FUNCTION public.f()\n RETURNS trigger\n LANGUAGE plpgsql\nAS $function$BEGIN RETURN NEW; END$function$",
                ),
                (
                    kinds::TRIGGER,
                    "trg",
                    "CREATE TRIGGER trg AFTER INSERT ON public.b_parent FOR EACH ROW EXECUTE FUNCTION f()",
                ),
            ],
        )
        .await;
        let drop_trigger = at(&s, "DROP TRIGGER IF EXISTS \"trg\" ON public.b_parent;", "");
        assert!(
            !s.contains("DROP TRIGGER IF EXISTS \"public\".\"trg\""),
            "{s}"
        );
        // The trigger before its function, both before the tables.
        assert!(drop_trigger < at(&s, "DROP FUNCTION", "\"f\""), "{s}");
        let first_drop = at(&s, "DROP TABLE", "");
        assert!(at(&s, "DROP FUNCTION", "\"f\"") < first_drop, "{s}");
        // Every key out of the way first, the cycle's too.
        for (table, key) in [
            ("a_child", "a_child_fk"),
            ("c_self", "c_self_fk"),
            ("d_x", "d_x_fk"),
            ("e_y", "e_y_fk"),
        ] {
            let unlock = format!(
                "ALTER TABLE IF EXISTS \"public\".\"{table}\" DROP CONSTRAINT IF EXISTS \"{key}\";"
            );
            assert!(at(&s, &unlock, "") < first_drop, "{s}");
        }
        // The child dropped before its parent, created after it.
        assert!(at(&s, "DROP TABLE", "\"a_child\"") < at(&s, "DROP TABLE", "\"b_parent\""));
        assert!(at(&s, "CREATE TABLE", "\"b_parent\"") < at(&s, "CREATE TABLE", "\"a_child\""));
        // The type dropped after the tables and created before them.
        assert!(
            last(&s, "DROP TABLE") < at(&s, "DROP TYPE", "\"mood\""),
            "{s}"
        );
        assert!(
            at(&s, "CREATE TYPE", "\"mood\"") < at(&s, "CREATE TABLE", ""),
            "{s}"
        );
        // The keys come back once the tables exist.
        assert!(last(&s, "CREATE TABLE") < at(&s, "ALTER TABLE \"public\".\"e_y\" ADD", ""));
    }

    /// The key checks stay off from the DROPs to the end of the script, as
    /// a dump does: tables, rows and keys go in unchecked, so a key to a
    /// table the copy doesn't have (the source kept one with the checks off,
    /// or the table was left out of the copy) restores too (issue #346).
    #[tokio::test]
    async fn a_mysql_copy_keeps_the_key_checks_off_to_the_end() {
        let data = HashMap::from([
            ("d_x".to_string(), vec![vec![json!(1), json!(1)]]),
            ("e_y".to_string(), vec![vec![json!(1), json!(1)]]),
        ]);
        let s = copy("mysql", None, referencing(None), &[], data).await;
        let off = at(&s, "SET FOREIGN_KEY_CHECKS = 0;", "");
        let on = at(&s, "SET FOREIGN_KEY_CHECKS = 1;", "");
        assert_eq!(s.matches("SET FOREIGN_KEY_CHECKS").count(), 2, "{s}");
        assert!(off < at(&s, "DROP TABLE", ""), "{s}");
        assert!(last(&s, "CREATE TABLE") < on, "{s}");
        assert!(last(&s, "INSERT INTO") < on, "{s}");
        assert!(last(&s, "ALTER TABLE") < on, "{s}");
        assert!(
            s[on..].lines().skip(1).all(|l| {
                let l = l.trim();
                l.is_empty() || l.starts_with("--")
            }),
            "{s}"
        );
        assert!(at(&s, "DROP TABLE", "`a_child`") < at(&s, "DROP TABLE", "`b_parent`"));
        assert!(at(&s, "CREATE TABLE", "`b_parent`") < at(&s, "CREATE TABLE", "`a_child`"));
    }

    #[tokio::test]
    async fn a_sql_server_copy_drops_the_keys_before_the_tables() {
        let s = structure_copy("sqlserver", Some("dbo"), referencing(Some("dbo")), &[]).await;
        let first_drop = at(&s, "DROP TABLE", "");
        for (table, key) in [
            ("a_child", "a_child_fk"),
            ("d_x", "d_x_fk"),
            ("e_y", "e_y_fk"),
        ] {
            let check = at(
                &s,
                &format!("IF OBJECT_ID(N'[dbo].[{key}]', N'F') IS NOT NULL"),
                "",
            );
            let unlock = at(
                &s,
                &format!("ALTER TABLE [dbo].[{table}] DROP CONSTRAINT [{key}];"),
                "",
            );
            assert!(check < unlock && unlock < first_drop, "{s}");
        }
        assert!(at(&s, "DROP TABLE", "[a_child]") < at(&s, "DROP TABLE", "[b_parent]"));
    }

    /// Another database may not have the tables' schema.
    #[tokio::test]
    async fn a_copy_makes_the_schemas_it_needs() {
        let s = structure_copy("postgres", Some("ventas"), referencing(Some("ventas")), &[]).await;
        let schema = at(&s, "CREATE SCHEMA IF NOT EXISTS \"ventas\";", "");
        assert!(schema < at(&s, "CREATE TABLE", ""), "{s}");
        let s = structure_copy("postgres", Some("public"), referencing(Some("public")), &[]).await;
        assert!(!s.contains("CREATE SCHEMA"), "{s}");
        let s = structure_copy(
            "sqlserver",
            Some("ventas"),
            referencing(Some("ventas")),
            &[],
        )
        .await;
        let schema = at(
            &s,
            "IF SCHEMA_ID(N'ventas') IS NULL EXEC(N'CREATE SCHEMA [ventas]')",
            "",
        );
        assert!(schema < at(&s, "CREATE TABLE", ""), "{s}");
        // MySQL's databases are no schemas to make.
        let s = structure_copy("mysql", None, referencing(None), &[]).await;
        assert!(!s.contains("CREATE SCHEMA"), "{s}");
    }

    /// Issue #240: a database script with data restores a 1 MiB BLOB and a
    /// 200K text byte for byte: the cells used to be cut for display (1 KiB
    /// of a binary), also in what a script writes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sqlite_copy_keeps_big_values_whole() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let (src, dst) = (
            dir.join(format!("dbine-big-src-{pid}.db")),
            dir.join(format!("dbine-big-dst-{pid}.db")),
        );
        for p in [&src, &dst] {
            let _ = std::fs::remove_file(p);
        }
        let cfg = |p: &std::path::Path| dbine_driver::ConnectionConfig {
            driver: "sqlite".into(),
            host: p.display().to_string(),
            ..Default::default()
        };
        let driver = dbine_drivers::find("sqlite").unwrap();
        async fn exec(s: &mut Box<dyn dbine_driver::Session>, sql: String) -> QueryOutcome {
            let mut out = QueryOutcome::default();
            s.execute(&sql, 10, &mut out).await.unwrap();
            assert_eq!(out.error, None);
            out
        }
        let mut s = driver.connect(&cfg(&src), None).await.unwrap();
        exec(
            &mut s,
            "CREATE TABLE t (id INTEGER PRIMARY KEY, b BLOB, txt TEXT);
             INSERT INTO t VALUES (1, randomblob(1048576), NULL);"
                .into(),
        )
        .await;
        // 1 MiB of any bytes above; 200K characters.
        exec(
            &mut s,
            format!("UPDATE t SET txt = '{}'", "ñ''x\\".repeat(50_000)),
        )
        .await;
        let objects = vec![ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: "t".into(),
        }];
        let entry = Arc::new(crate::state::SessionEntry {
            connection_id: "c".into(),
            database: String::new(),
            session: tokio::sync::Mutex::new(s),
            cancel: tokio::sync::Notify::new(),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            interrupter: None,
            autocommit: std::sync::atomic::AtomicBool::new(true),
            switched_to: std::sync::Mutex::new(None),
            process_id: Default::default(),
        });
        let args = GenerateArgs {
            script_id: "big".into(),
            connection_id: "c".into(),
            database: String::new(),
            objects,
            options: ScriptOptions {
                create: true,
                data: true,
                ..Default::default()
            },
            path: None,
            target_driver: None,
            data_tables: None,
            per_object: false,
            managed: false,
        };
        let script = generate(None, driver, &entry, &args)
            .await
            .unwrap()
            .script
            .unwrap();
        drop(entry);
        assert!(!script.contains('…'));
        let mut d = driver.connect(&cfg(&dst), None).await.unwrap();
        exec(&mut d, script).await;
        let out = exec(
            &mut d,
            format!(
                "ATTACH '{}' AS src;
                 SELECT length(t.b), length(t.txt), t.b = s.b AND t.txt = s.txt
                 FROM t JOIN src.t s ON s.id = t.id",
                src.display()
            ),
        )
        .await;
        drop(d);
        for p in [&src, &dst] {
            let _ = std::fs::remove_file(p);
        }
        let r = out
            .results
            .iter()
            .rev()
            .find(|r| !r.columns.is_empty())
            .unwrap();
        assert_eq!(r.rows[0], vec![json!(1_048_576), json!(200_000), json!(1)]);
    }

    /// Issue #240: a row that failed ended its batch before `SET
    /// IDENTITY_INSERT … OFF`, and the next table's ON then failed too.
    #[tokio::test]
    async fn sql_server_identity_insert_goes_off_in_a_batch_of_its_own() {
        let mut t = keyed(Some("dbo"), "t", &[]);
        t.columns[0].auto_increment = true;
        let data = HashMap::from([("t".to_string(), vec![vec![json!(1)], vec![json!(5)]])]);
        let s = copy("sqlserver", Some("dbo"), vec![t], &[], data).await;
        let on = at(&s, "SET IDENTITY_INSERT [dbo].[t] ON;", "");
        let insert = at(&s, "INSERT INTO [dbo].[t]", "");
        let off = at(&s, "SET IDENTITY_INSERT [dbo].[t] OFF;", "");
        assert!(on < insert && insert < off, "{s}");
        assert!(s[..off].trim_end().ends_with("GO"), "{s}");
    }

    /// Issue #240: SQLite checks the keys inside CREATE TABLE as rows go
    /// in, so tables that reference each other couldn't be filled.
    #[tokio::test]
    async fn a_sqlite_copy_fills_tables_with_the_key_checks_off() {
        let data = HashMap::from([
            ("d_x".to_string(), vec![vec![json!(1), json!(1)]]),
            ("e_y".to_string(), vec![vec![json!(1), json!(1)]]),
        ]);
        let s = copy("sqlite", None, referencing(None), &[], data).await;
        let first = at(&s, "INSERT INTO", "");
        let last_insert = last(&s, "INSERT INTO");
        let off = s[..first]
            .rfind("PRAGMA foreign_keys = OFF;")
            .expect("off before the rows");
        let on = s[last_insert..]
            .find("PRAGMA foreign_keys = ON;")
            .expect("on after them");
        assert!(off > last(&s, "CREATE TABLE") && on > 0, "{s}");
    }

    /// SQLite writes its keys inside CREATE TABLE, unnamed: it stops
    /// checking them while the tables go.
    #[tokio::test]
    async fn a_sqlite_copy_drops_tables_with_the_key_checks_off() {
        let s = structure_copy("sqlite", None, referencing(None), &[]).await;
        let off = at(&s, "PRAGMA foreign_keys = OFF;", "");
        let on = at(&s, "PRAGMA foreign_keys = ON;", "");
        assert!(off < at(&s, "DROP TABLE", ""), "{s}");
        assert!(
            last(&s, "DROP TABLE") < on && on < at(&s, "CREATE TABLE", ""),
            "{s}"
        );
        assert!(at(&s, "CREATE TABLE", "\"b_parent\"") < at(&s, "CREATE TABLE", "\"a_child\""));
    }

    /// DuckDB writes the keys inside CREATE TABLE: a table referencing one
    /// not created yet failed.
    #[tokio::test]
    async fn a_duckdb_copy_creates_the_referenced_table_first() {
        let tables = vec![
            keyed(
                Some("main"),
                "a_child",
                &[("a_child_fk", "parent_id", "b_parent")],
            ),
            keyed(Some("main"), "b_parent", &[]),
        ];
        let s = structure_copy("duckdb", Some("main"), tables, &[]).await;
        assert!(
            at(&s, "CREATE TABLE", "b_parent") < at(&s, "CREATE TABLE", "a_child"),
            "{s}"
        );
        assert!(
            at(&s, "DROP TABLE", "a_child") < at(&s, "DROP TABLE", "b_parent"),
            "{s}"
        );
    }

    /// A session of the app's own kind on `s`.
    fn entry_on(s: Box<dyn dbine_driver::Session>, db: &str) -> Arc<crate::state::SessionEntry> {
        Arc::new(crate::state::SessionEntry {
            connection_id: "c".into(),
            database: db.into(),
            session: tokio::sync::Mutex::new(s),
            cancel: tokio::sync::Notify::new(),
            cancelled: std::sync::atomic::AtomicBool::new(false),
            interrupter: None,
            autocommit: std::sync::atomic::AtomicBool::new(true),
            switched_to: std::sync::Mutex::new(None),
            process_id: Default::default(),
        })
    }

    /// The first cell of `sql`'s first result with columns, as text (an
    /// error's text).
    async fn cell_of(entry: &crate::state::SessionEntry, sql: &str) -> String {
        let mut out = QueryOutcome::default();
        let r = entry.session.lock().await.execute(sql, 10, &mut out).await;
        match r {
            Ok(()) => out
                .results
                .iter()
                .find(|r| !r.columns.is_empty())
                .and_then(|r| r.rows.first())
                .and_then(|row| row.first())
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
                .unwrap_or_default(),
            Err(e) => format!("error: {e}"),
        }
    }

    /// A script that fails half-way through: run as a file, stopping at
    /// the error and going on after it.
    const HALF_WAY: &str = "-- restore\nDROP TABLE IF EXISTS u346;\n\
                            CREATE TABLE u346 (id INTEGER PRIMARY KEY);\n\
                            INSERT INTO u346 VALUES (1);\nINSERT INTO u346 VALUES (1);\n\
                            INSERT INTO u346 VALUES (2);\n";

    /// [`HALF_WAY`] run as a file on `entry`, stopping at the error and
    /// going on after it: (statements run, its errors, the ids left) each.
    async fn run_half_way(
        driver: &dyn Driver,
        entry: &crate::state::SessionEntry,
        file: &std::path::Path,
    ) -> Vec<(u64, Vec<String>, String)> {
        std::fs::write(file, HALF_WAY).unwrap();
        let path = file.display().to_string();
        let mut runs = Vec::new();
        for go_on in [false, true] {
            let (n, errors) = run_file(driver, entry, &path, go_on, |_, _, _| {})
                .await
                .unwrap();
            // Rows and the highest id: 11 for (1), 22 for (1), (2).
            let ids = cell_of(
                entry,
                "SELECT COUNT(*) * 10 + COALESCE(MAX(id), 0) FROM u346",
            )
            .await;
            runs.push((n, errors, ids));
        }
        let _ = std::fs::remove_file(file);
        runs
    }

    /// What [`run_half_way`] must give: the error names the statement that
    /// failed (not the chunk's first line); stopping, what ran before it
    /// stays; going on, what follows it in the same chunk runs too.
    fn check_half_way(runs: &[(u64, Vec<String>, String)]) {
        let named = |errors: &[String]| {
            errors.len() == 1 && errors[0].starts_with("INSERT INTO u346 VALUES (1) — ")
        };
        assert!(named(&runs[0].1), "{runs:?}");
        assert_eq!((runs[0].0, runs[0].2.as_str()), (3, "11"), "{runs:?}");
        assert!(named(&runs[1].1), "{runs:?}");
        assert_eq!((runs[1].0, runs[1].2.as_str()), (4, "22"), "{runs:?}");
    }

    /// Issue #346 (Run script file): an error named its chunk's first line,
    /// and going on after errors skipped the rest of the chunk.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_script_file_names_the_failing_statement_and_goes_on_after_it() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let (db, file) = (
            dir.join(format!("dbine-run346-{pid}.db")),
            dir.join(format!("dbine-run346-{pid}.sql")),
        );
        let _ = std::fs::remove_file(&db);
        let driver = dbine_drivers::find("sqlite").unwrap();
        let cfg = dbine_driver::ConnectionConfig {
            driver: "sqlite".into(),
            host: db.display().to_string(),
            ..Default::default()
        };
        let entry = entry_on(driver.connect(&cfg, None).await.unwrap(), "");
        let runs = run_half_way(driver.as_ref(), &entry, &file).await;
        drop(entry);
        let _ = std::fs::remove_file(&db);
        check_half_way(&runs);
    }

    /// Issue #346 on SQLite: its keys go inside CREATE TABLE, which doesn't
    /// check what they reference, and the rows go in with the checks off,
    /// so a copy with a key to a table it doesn't have restores already.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_sqlite_copy_with_a_key_to_a_missing_table_restores() {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let (src, dst, file) = (
            dir.join(format!("dbine-copy346-src-{pid}.db")),
            dir.join(format!("dbine-copy346-dst-{pid}.db")),
            dir.join(format!("dbine-copy346-{pid}.sql")),
        );
        let cfg = |p: &std::path::Path| dbine_driver::ConnectionConfig {
            driver: "sqlite".into(),
            host: p.display().to_string(),
            ..Default::default()
        };
        let driver = dbine_drivers::find("sqlite").unwrap();
        let source = entry_on(driver.connect(&cfg(&src), None).await.unwrap(), "");
        let made = cell_of(
            &source,
            "PRAGMA foreign_keys = OFF;
             CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES parent (id));
             CREATE TABLE orphan (id INTEGER PRIMARY KEY, gone_id INTEGER REFERENCES gone (id));
             INSERT INTO parent VALUES (1); INSERT INTO child VALUES (1, 1);
             INSERT INTO orphan VALUES (1, 7);
             PRAGMA foreign_keys = ON;",
        )
        .await;
        let objects: Vec<ObjectRef> = match source.session.lock().await.list_objects().await {
            Ok(list) => list
                .into_iter()
                .map(|o| ObjectRef {
                    kind: o.kind,
                    schema: o.schema,
                    name: o.name,
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        let args = GenerateArgs {
            script_id: "copy346".into(),
            connection_id: "c".into(),
            database: String::new(),
            objects,
            options: ScriptOptions {
                drop: true,
                if_exists: true,
                create: true,
                indexes: true,
                foreign_keys: true,
                definitions: true,
                data: true,
                data_limit: None,
            },
            path: Some(file.display().to_string()),
            target_driver: None,
            data_tables: None,
            per_object: false,
            managed: false,
        };
        let generated = generate(None, driver, &source, &args).await.map(|_| ());
        drop(source);
        let target = entry_on(driver.connect(&cfg(&dst), None).await.unwrap(), "");
        let path = file.display().to_string();
        let restored = run_file(driver.as_ref(), &target, &path, true, |_, _, _| {}).await;
        let rows = cell_of(
            &target,
            "SELECT (SELECT COUNT(*) FROM parent) + (SELECT COUNT(*) FROM child) + (SELECT COUNT(*) FROM orphan)",
        )
        .await;
        let checks = cell_of(&target, "PRAGMA foreign_keys").await;
        drop(target);
        for p in [&src, &dst, &file] {
            let _ = std::fs::remove_file(p);
        }
        assert_eq!(made, "", "source");
        assert!(generated.is_ok(), "{generated:?}");
        let (_, errors) = restored.unwrap();
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!((rows.as_str(), checks.as_str()), ("3", "1"));
    }

    /// [`a_script_file_names_the_failing_statement_and_goes_on_after_it`]
    /// on PostgreSQL, which runs a chunk as one transaction: a failure
    /// undoes the statements before it, sent again.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs dbine-test-postgres"]
    async fn live_postgres_a_script_file_goes_on_after_the_failing_statement() {
        let url = std::env::var("DBINE_TEST_POSTGRES_URL")
            .unwrap_or_else(|_| "postgres://postgres:pw@127.0.0.1:25010/postgres".into());
        let rest = url.split_once("://").map_or(url.as_str(), |(_, r)| r);
        let rest = rest.split(['/', '?']).next().unwrap_or(rest);
        let (auth, hostport) = rest.rsplit_once('@').unwrap_or(("", rest));
        let (user, pass) = auth.split_once(':').unwrap_or((auth, ""));
        let (host, port) = hostport.rsplit_once(':').unwrap_or((hostport, "5432"));
        let cfg = dbine_driver::ConnectionConfig {
            driver: "postgres".into(),
            host: host.into(),
            port: port.parse().unwrap_or(5432),
            username: Some(user.into()),
            password: Some(pass.into()),
            database: "postgres".into(),
            ..Default::default()
        };
        let driver = dbine_drivers::find("postgres").unwrap();
        let entry = entry_on(
            driver.connect(&cfg, Some("postgres")).await.unwrap(),
            "postgres",
        );
        let file = std::env::temp_dir().join(format!("dbine-run346-pg-{}.sql", std::process::id()));
        let runs = run_half_way(driver.as_ref(), &entry, &file).await;
        cell_of(&entry, "DROP TABLE IF EXISTS u346").await;
        check_half_way(&runs);
    }

    /// [`a_script_file_names_the_failing_statement_and_goes_on_after_it`]
    /// on MariaDB, which sends a chunk whole.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs dbine-test-mariadb"]
    async fn live_mariadb_a_script_file_goes_on_after_the_failing_statement() {
        use crate::commands::vector_live_tests::mariadb;
        let db = "dbine_e2e_run346";
        let driver = dbine_drivers::find("mariadb").unwrap();
        let admin = entry_on(driver.connect(&mariadb(""), None).await.unwrap(), "");
        cell_of(
            &admin,
            &format!("DROP DATABASE IF EXISTS {db}; CREATE DATABASE {db}"),
        )
        .await;
        let entry = entry_on(driver.connect(&mariadb(db), Some(db)).await.unwrap(), db);
        let file = std::env::temp_dir().join(format!("dbine-run346-my-{}.sql", std::process::id()));
        let runs = run_half_way(driver.as_ref(), &entry, &file).await;
        drop(entry);
        cell_of(&admin, &format!("DROP DATABASE IF EXISTS {db}")).await;
        check_half_way(&runs);
    }

    /// Going on after a statement that failed under `DELIMITER //`, the
    /// rest of the chunk is still read with that terminator: a trigger after
    /// it keeps its body whole.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs dbine-test-mariadb"]
    async fn live_mariadb_a_script_file_keeps_its_delimiter_after_an_error() {
        use crate::commands::vector_live_tests::mariadb;
        let db = "dbine_e2e_delim346";
        let driver = dbine_drivers::find("mariadb").unwrap();
        let admin = entry_on(driver.connect(&mariadb(""), None).await.unwrap(), "");
        cell_of(
            &admin,
            &format!("DROP DATABASE IF EXISTS {db}; CREATE DATABASE {db}"),
        )
        .await;
        let entry = entry_on(driver.connect(&mariadb(db), Some(db)).await.unwrap(), db);
        let file = std::env::temp_dir().join(format!("dbine-delim346-{}.sql", std::process::id()));
        std::fs::write(
            &file,
            "CREATE TABLE v346 (id INT);\nDELIMITER //\nINSERT INTO nope346 VALUES (1)//\n\
             CREATE TRIGGER v346_t BEFORE INSERT ON v346 FOR EACH ROW BEGIN SET NEW.id = NEW.id + 1; END//\n\
             DELIMITER ;\nINSERT INTO v346 VALUES (1);\n",
        )
        .unwrap();
        let path = file.display().to_string();
        let ran = run_file(driver.as_ref(), &entry, &path, true, |_, _, _| {}).await;
        let id = cell_of(&entry, "SELECT MAX(id) FROM v346").await;
        drop(entry);
        let _ = std::fs::remove_file(&file);
        cell_of(&admin, &format!("DROP DATABASE IF EXISTS {db}")).await;
        let (_, errors) = ran.unwrap();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].starts_with("INSERT INTO nope346 VALUES (1) — "),
            "{errors:?}"
        );
        // The trigger, then the row through it.
        assert_eq!(id, "2");
    }

    #[test]
    fn the_terminator_in_effect_goes_with_the_rest() {
        let d = dbine_driver::ScriptDialect::mysql();
        let text = "SELECT 1;\ndelimiter //\nSELECT 2//\nSELECT 3//\n";
        let units = dbine_driver::sql::split_script(text, &d);
        let at = text.find("SELECT 3").unwrap();
        assert_eq!(terminator_directive(text, &units, at), "delimiter //\n");
        assert_eq!(
            terminator_directive(text, &units, text.find("SELECT 1").unwrap()),
            ""
        );
        let db2 = "--#SET TERMINATOR @\nVALUES 1@\nVALUES 2@\n";
        let units = dbine_driver::sql::split_script(db2, &d);
        let at = db2.find("VALUES 2").unwrap();
        assert_eq!(
            terminator_directive(db2, &units, at),
            "--#SET TERMINATOR @\n"
        );
    }

    /// Issue #346: a MariaDB copy whose source has a key to a table that
    /// isn't there (kept with the key checks off) failed to restore into an
    /// empty database: errno 150 at that key's ALTER TABLE.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs dbine-test-mariadb"]
    async fn live_mariadb_a_copy_with_a_key_to_a_missing_table_restores() {
        use crate::commands::vector_live_tests::mariadb;
        let (src, dst) = ("dbine_e2e_copy346_src", "dbine_e2e_copy346_dst");
        let driver = dbine_drivers::find("mariadb").unwrap();
        let admin = entry_on(driver.connect(&mariadb(""), None).await.unwrap(), "");
        let drop_both = format!("DROP DATABASE IF EXISTS {src}; DROP DATABASE IF EXISTS {dst}");
        cell_of(&admin, &drop_both).await;
        cell_of(
            &admin,
            &format!("CREATE DATABASE {src}; CREATE DATABASE {dst}"),
        )
        .await;
        let source = entry_on(driver.connect(&mariadb(src), Some(src)).await.unwrap(), src);
        let made = cell_of(
            &source,
            "SET FOREIGN_KEY_CHECKS = 0;
             CREATE TABLE parent (id INT PRIMARY KEY);
             CREATE TABLE child (id INT PRIMARY KEY, parent_id INT,
               CONSTRAINT child_parent FOREIGN KEY (parent_id) REFERENCES parent (id));
             CREATE TABLE orphan (id INT PRIMARY KEY, gone_id INT,
               CONSTRAINT orphan_gone FOREIGN KEY (gone_id) REFERENCES gone (id));
             INSERT INTO parent VALUES (1); INSERT INTO child VALUES (1, 1);
             INSERT INTO orphan VALUES (1, 7);
             SET FOREIGN_KEY_CHECKS = 1",
        )
        .await;
        // As the Backups view lists them.
        let objects: Vec<ObjectRef> = match source.session.lock().await.list_objects().await {
            Ok(list) => list
                .into_iter()
                .map(|o| ObjectRef {
                    kind: o.kind,
                    schema: o.schema,
                    name: o.name,
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        let file = std::env::temp_dir().join(format!("dbine-copy346-{}.sql", std::process::id()));
        let args = GenerateArgs {
            script_id: "copy346".into(),
            connection_id: "c".into(),
            database: src.into(),
            objects,
            options: ScriptOptions {
                drop: true,
                if_exists: true,
                create: true,
                indexes: true,
                foreign_keys: true,
                definitions: true,
                data: true,
                data_limit: None,
            },
            path: Some(file.display().to_string()),
            target_driver: None,
            data_tables: None,
            per_object: false,
            managed: false,
        };
        let generated = generate(None, driver, &source, &args).await.map(|_| ());
        drop(source);
        let target = entry_on(driver.connect(&mariadb(dst), Some(dst)).await.unwrap(), dst);
        let path = file.display().to_string();
        let restored = run_file(driver.as_ref(), &target, &path, true, |_, _, _| {}).await;
        let keys = cell_of(
            &target,
            &format!(
                "SELECT COUNT(*) FROM information_schema.REFERENTIAL_CONSTRAINTS \
                 WHERE CONSTRAINT_SCHEMA = '{dst}'"
            ),
        )
        .await;
        let rows = cell_of(
            &target,
            "SELECT (SELECT COUNT(*) FROM parent) + (SELECT COUNT(*) FROM child) + (SELECT COUNT(*) FROM orphan)",
        )
        .await;
        let checks = cell_of(&target, "SELECT @@FOREIGN_KEY_CHECKS").await;
        drop(target);
        let _ = std::fs::remove_file(&file);
        cell_of(&admin, &drop_both).await;
        assert_eq!(made, "", "source");
        assert!(generated.is_ok(), "{generated:?}");
        let (_, errors) = restored.unwrap();
        assert_eq!(errors, Vec::<String>::new());
        assert_eq!((keys.as_str(), rows.as_str()), ("2", "3"));
        // The script turns the checks back on at its end.
        assert_eq!(checks, "1");
    }
}
