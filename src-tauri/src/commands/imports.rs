//! Importing data files into a table / collection (docs/api-commands.md).
//! The rows become the driver's own insert script (SQL INSERTs,
//! `insertMany`, `_bulk`…) run in batches, so every engine imports the same way.
//! Into an existing table the rows can also be matched by key (update the
//! ones that exist, insert the rest, or skip them): see [`import_match`].

use crate::commands::import_match::{self, Counts, KeyCols};
use crate::commands::schema::driver_of;
use crate::commands::{typed_scripts, vectors};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::import::{self, ImportFormat, ImportOptions, Preview};
use dbine_driver::transfer::{BatchSource, Cell, RowBatch, TransferColumn};
use dbine_driver::{
    DdlParts, ObjectRef, QueryOutcome, TableSchema, WriteMode, WriteResult, WriteSpec,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

#[derive(Deserialize)]
pub struct PreviewArgs {
    pub path: String,
    pub format: ImportFormat,
    #[serde(default)]
    pub options: ImportOptions,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn preview_import_file(args: PreviewArgs) -> CommandResult<Preview> {
    tokio::task::spawn_blocking(move || {
        import::preview(&PathBuf::from(&args.path), args.format, &args.options, 50)
    })
    .await
    .map_err(|e| CommandError::Internal(e.to_string()))?
    .map_err(|e| CommandError::BadRequest(format!("no se pudo leer el archivo: {e}")))
}

#[derive(Deserialize)]
pub struct Mapping {
    pub source: String,
    pub target: String,
}

#[derive(Deserialize)]
pub struct ImportArgs {
    pub import_id: String,
    pub connection_id: String,
    pub database: String,
    pub path: String,
    pub format: ImportFormat,
    #[serde(default)]
    pub options: ImportOptions,
    pub target: ObjectRef,
    /// Created before importing (the new-table option).
    pub create_table: Option<TableSchema>,
    pub mapping: Vec<Mapping>,
    #[serde(default = "default_batch")]
    pub batch: usize,
    /// What to do with the rows whose key the table already has (an
    /// existing table only): `insert` (the default: every row is inserted,
    /// an existing key fails), `update`, `upsert` or `insert_new`.
    #[serde(default)]
    pub existing: WriteMode,
    /// The target columns rows are matched by (every mode but `insert`).
    #[serde(default)]
    pub key: Vec<String>,
    /// Match by DBine's own lookup even where the engine writes by mode:
    /// the live tests check that path on engines that have both.
    #[serde(skip)]
    pub lookup_only: bool,
}

fn default_batch() -> usize {
    500
}

#[derive(Serialize)]
pub struct ImportResult {
    /// Rows read from the file.
    pub rows: u64,
    pub inserted: u64,
    pub updated: u64,
    /// Rows left out: their key exists (`insert_new`) or doesn't (`update`).
    pub skipped: u64,
    pub elapsed_ms: u64,
    /// How the rows were matched: `engine` (the engine's own write by
    /// mode) or `lookup` (DBine looked the keys up); absent for a plain
    /// insert.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_by: Option<&'static str>,
}

/// `import-progress`: rows inserted so far, and the file's row count once
/// it is known (in-memory formats: right after parsing; CSV/TSV: when a
/// background pass has counted the records). `phase` is a key the UI
/// translates: `reading` while the file is parsed, `inserting` after;
/// matching by key, `checking` while the keys are checked and `writing`
/// after, with the counts so far when they're known (a lookup's batches).
#[derive(Clone, Serialize)]
pub(crate) struct ImportProgress {
    id: String,
    rows: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    total: Option<u64>,
    phase: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    counts: Option<ProgressCounts>,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct ProgressCounts {
    inserted: u64,
    updated: u64,
    skipped: u64,
}

impl From<Counts> for ProgressCounts {
    fn from(c: Counts) -> Self {
        ProgressCounts {
            inserted: c.inserted,
            updated: c.updated,
            skipped: c.skipped,
        }
    }
}

/// Minimum time between two progress events of one import.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);

/// Records in a delimited file, the way the import's CSV reader splits them:
/// quotes only open at the start of a field, `""` inside quotes is a quote,
/// `\r`, `\n` and `\r\n` end a record, empty lines don't count. Stops early
/// (returning `None`) when `stop` is set.
fn count_records(mut r: impl Read, delim: u8, stop: &AtomicBool) -> std::io::Result<Option<u64>> {
    #[derive(Clone, Copy, PartialEq)]
    enum St {
        FieldStart,
        Field,
        Quoted,
        QuoteInQuoted,
    }
    let mut buf = vec![0u8; 1 << 16];
    let (mut st, mut has, mut count, mut first) = (St::FieldStart, false, 0u64, true);
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let mut chunk = &buf[..n];
        if first {
            first = false;
            chunk = chunk
                .strip_prefix(b"\xEF\xBB\xBF".as_slice())
                .unwrap_or(chunk);
        }
        for &b in chunk {
            let term = b == b'\n' || b == b'\r';
            st = match st {
                St::Quoted => {
                    if b == b'"' {
                        St::QuoteInQuoted
                    } else {
                        St::Quoted
                    }
                }
                St::FieldStart if b == b'"' => {
                    has = true;
                    St::Quoted
                }
                St::QuoteInQuoted if b == b'"' => St::Quoted,
                _ if term => {
                    if has {
                        count += 1;
                        has = false;
                    }
                    St::FieldStart
                }
                _ => {
                    has = true;
                    if b == delim {
                        St::FieldStart
                    } else {
                        St::Field
                    }
                }
            };
        }
    }
    Ok(Some(count + has as u64))
}

/// The delimiter the import's CSV reader uses for this file (same rule:
/// the chosen one, the format's, or `;`/tab when the first line has more of
/// them than commas).
fn csv_delimiter(path: &Path, format: ImportFormat, opts: &ImportOptions) -> u8 {
    if let Some(d) = opts.delimiter.bytes().next() {
        return d;
    }
    match format {
        ImportFormat::Tsv => b'\t',
        ImportFormat::CsvSemicolon => b';',
        _ => {
            use std::io::BufRead;
            let mut line = String::new();
            let _ =
                std::fs::File::open(path).map(|f| std::io::BufReader::new(f).read_line(&mut line));
            let count = |c: char| line.matches(c).count();
            if count(';') > count(',') {
                b';'
            } else if count('\t') > count(',') {
                b'\t'
            } else {
                b','
            }
        }
    }
}

#[tauri::command(rename_all = "camelCase")]
pub async fn import_file(
    app: AppHandle,
    state: State<'_, AppState>,
    args: ImportArgs,
) -> CommandResult<ImportResult> {
    let progress: Progress = Arc::new(move |p: ImportProgress| {
        let _ = app.emit("import-progress", p);
    });
    import_with(&state, args, progress).await
}

/// Where an import's progress goes (the `import-progress` event).
pub(crate) type Progress = Arc<dyn Fn(ImportProgress) + Send + Sync>;

/// [`import_file`]'s work, its progress through `progress`.
pub(crate) async fn import_with(
    state: &AppState,
    args: ImportArgs,
    progress: Progress,
) -> CommandResult<ImportResult> {
    let started = std::time::Instant::now();
    let driver = driver_of(state, &args.connection_id)?;
    let matching = args.existing != WriteMode::Insert;
    if matching {
        if args.existing == WriteMode::Replace {
            return Err(CommandError::BadRequest(
                "la importación no reemplaza el contenido de la tabla".into(),
            ));
        }
        if args.create_table.is_some() {
            return Err(CommandError::BadRequest(
                "una tabla nueva no tiene filas: elegí «insertar todas las filas»".into(),
            ));
        }
        // Refused before reading the file: one batch written and the next
        // one's update refused would leave half an import.
        if matches!(args.existing, WriteMode::Update | WriteMode::Upsert)
            && driver.append_only().applies_to(&args.target.kind)
        {
            return Err(CommandError::BadRequest(format!(
                "{} no cambia filas que ya existen, solo agrega nuevas: elegí «insertar todas las filas» o «insertar solo las filas nuevas»",
                driver.info().name
            )));
        }
    }
    let key = format!("import:{}", args.import_id);
    let entry = state
        .dedicated_session(&key, &args.connection_id, &args.database, false)
        .await?;

    let path = PathBuf::from(&args.path);
    let emit = |rows: u64, total: Option<u64>, phase: &'static str, counts: Option<Counts>| {
        progress(ImportProgress {
            id: args.import_id.clone(),
            rows,
            total,
            phase,
            counts: counts.map(Into::into),
        });
    };
    // CSV/TSV are read as a stream: a background pass counts their records
    // for the total and stops when the import ends.
    let total = Arc::new(AtomicU64::new(u64::MAX));
    let done = Arc::new(AtomicU64::new(0));
    let stop_count = Arc::new(AtomicBool::new(false));
    let run = async {
        emit(0, None, "reading", None);
        let reader =
            tokio::task::block_in_place(|| import::open(&path, args.format, &args.options))
                .map_err(|e| {
                    CommandError::BadRequest(format!("no se pudo leer el archivo: {e}"))
                })?;
        // Source positions of the mapped columns, in target order.
        let picks: Vec<(usize, String)> = args
            .mapping
            .iter()
            .filter(|m| !m.target.is_empty())
            .filter_map(|m| {
                reader
                    .columns
                    .iter()
                    .position(|c| *c == m.source)
                    .map(|i| (i, m.target.clone()))
            })
            .collect();
        if picks.is_empty() {
            return Err(CommandError::BadRequest(
                "no hay columnas para importar: revisá la correspondencia".into(),
            ));
        }
        let columns: Vec<String> = picks.iter().map(|(_, t)| t.clone()).collect();
        let pick = |row: Vec<Value>| -> Vec<Value> {
            picks
                .iter()
                .map(|(i, _)| row.get(*i).cloned().unwrap_or(Value::Null))
                .collect()
        };

        // The target's column types: as it describes them, or as the
        // import creates them.
        let types: Vec<(String, String)> = match &args.create_table {
            Some(t) => t
                .columns
                .iter()
                .map(|c| (c.name.clone(), c.data_type.clone()))
                .collect(),
            None => {
                let mut s = entry.session.lock().await;
                s.columns(&args.target)
                    .await
                    .map(|cols| cols.into_iter().map(|c| (c.name, c.data_type)).collect())
                    .unwrap_or_default()
            }
        };

        // Matching by key: the key and every row's value of it are checked
        // before anything is written (a second read of the file).
        let matched = if matching {
            let keys =
                KeyCols::new(&args.key, &columns, &types).map_err(CommandError::BadRequest)?;
            if args.existing == WriteMode::Update && keys.at.len() == columns.len() {
                return Err(CommandError::BadRequest(
                    "para actualizar hace falta al menos una columna además de la clave".into(),
                ));
            }
            emit(0, None, "checking", None);
            let n = tokio::task::block_in_place(|| {
                let again = import::open(&path, args.format, &args.options).map_err(|e| {
                    CommandError::BadRequest(format!("no se pudo leer el archivo: {e}"))
                })?;
                import_match::check_keys(&keys, again.map(|r| r.map(pick)))
            })?;
            total.store(n, Ordering::Relaxed);
            Some(keys)
        } else {
            None
        };

        // Formats parsed whole into memory already hold every row: take them
        // out of the reader to know how many there are.
        let mut source: Box<dyn Iterator<Item = std::io::Result<Vec<Value>>> + Send> = match reader
            .format
        {
            ImportFormat::Json
            | ImportFormat::JsonLines
            | ImportFormat::Xlsx
            | ImportFormat::Xml => {
                let all = reader.collect::<std::io::Result<Vec<_>>>().map_err(|e| {
                    CommandError::BadRequest(format!("error leyendo el archivo: {e}"))
                })?;
                total.store(all.len() as u64, Ordering::Relaxed);
                Box::new(all.into_iter().map(Ok))
            }
            _ if matched.is_some() => Box::new(reader),
            format => {
                let (total, stop) = (total.clone(), stop_count.clone());
                let delim = csv_delimiter(&path, format, &args.options);
                let (path, header) = (path.clone(), args.options.header);
                let (progress, id, done) = (progress.clone(), args.import_id.clone(), done.clone());
                tokio::task::spawn_blocking(move || {
                    let Ok(Some(records)) =
                        std::fs::File::open(&path).and_then(|f| count_records(f, delim, &stop))
                    else {
                        return;
                    };
                    // The import's own events carry it from here; this one
                    // only matters when batches are slow.
                    let n = records.saturating_sub(header as u64);
                    total.store(n, Ordering::Relaxed);
                    if !stop.load(Ordering::Relaxed) {
                        let rows = done.load(Ordering::Relaxed);
                        progress(ImportProgress {
                            id,
                            rows,
                            total: Some(n),
                            phase: "inserting",
                            counts: None,
                        });
                    }
                });
                Box::new(reader)
            }
        };
        let known = || Some(total.load(Ordering::Relaxed)).filter(|t| *t != u64::MAX);

        let exec = |sql: String| {
            let entry = entry.clone();
            async move {
                let mut out = QueryOutcome::default();
                let mut s = entry.session.lock().await;
                tokio::select! {
                    r = s.execute(&sql, 1, &mut out) => r.map_err(CommandError::from),
                    _ = entry.cancel.notified() => Err(CommandError::Cancelled),
                }
            }
        };

        if let Some(t) = &args.create_table {
            let ddl = driver.table_ddl(
                t,
                DdlParts {
                    create: true,
                    indexes: true,
                    ..Default::default()
                },
            )?;
            exec(ddl)
                .await
                .map_err(|e| CommandError::Sql(format!("no se pudo crear {}: {e}", t.name)))?;
        }

        // The target's vector columns take the file's vectors (JSON-array
        // text, or arrays) as arrays.
        let target = Target::new(driver.info().id, &columns, &types);
        let batch = args.batch.clamp(1, 10_000);

        if let Some(keys) = matched {
            let ctx = Matching {
                entry: &entry,
                driver: driver.as_ref(),
                target_ref: &args.target,
                target: &target,
                columns: &columns,
                types: &types,
                keys: &keys,
                mode: args.existing,
                batch,
            };
            let emit_rows = |rows: u64, counts: Option<Counts>| {
                done.store(rows, Ordering::Relaxed);
                emit(rows, known(), "writing", counts);
            };
            emit(0, known(), "writing", None);
            let (counts, by) = if !args.lookup_only && driver.write_modes().contains(&args.existing)
            {
                (
                    ctx.by_engine(&mut source, &pick, &emit_rows).await?,
                    "engine",
                )
            } else {
                (
                    ctx.by_lookup(&mut source, &pick, &emit_rows).await?,
                    "lookup",
                )
            };
            let rows = counts.inserted + counts.updated + counts.skipped;
            emit(rows, known(), "writing", Some(counts));
            return Ok((rows, counts, Some(by)));
        }

        emit(0, known(), "inserting", None);
        let mut rows = 0u64;
        let mut last_emit = Instant::now();
        loop {
            if entry.cancelled.load(Ordering::SeqCst) {
                return Err(CommandError::Cancelled);
            }
            let chunk: Vec<Vec<Value>> = tokio::task::block_in_place(|| {
                source
                    .by_ref()
                    .take(batch)
                    .map(|r| r.map(pick))
                    .collect::<std::io::Result<_>>()
            })
            .map_err(|e| {
                CommandError::BadRequest(format!(
                    "error leyendo el archivo (fila {}): {e}",
                    rows + 1
                ))
            })?;
            if chunk.is_empty() {
                break;
            }
            let n = chunk.len() as u64;
            let script = target.script(driver.as_ref(), &args.target, &columns, chunk)?;
            exec(script)
                .await
                .map_err(|e| CommandError::Sql(format!("filas {}–{}: {e}", rows + 1, rows + n)))?;
            rows += n;
            done.store(rows, Ordering::Relaxed);
            if last_emit.elapsed() >= PROGRESS_EVERY {
                last_emit = Instant::now();
                emit(rows, known(), "inserting", None);
            }
        }
        emit(rows, known(), "inserting", None);
        Ok((
            rows,
            Counts {
                inserted: rows,
                ..Default::default()
            },
            None,
        ))
    };
    let res = run.await;
    stop_count.store(true, Ordering::Relaxed);
    state.sessions.remove(&key);
    let (rows, counts, matched_by) = res?;
    Ok(ImportResult {
        rows,
        inserted: counts.inserted,
        updated: counts.updated,
        skipped: counts.skipped,
        elapsed_ms: started.elapsed().as_millis() as u64,
        matched_by,
    })
}

type FileRows = Box<dyn Iterator<Item = std::io::Result<Vec<Value>>> + Send>;

/// An import matching rows by key, and what it writes with.
struct Matching<'a> {
    entry: &'a Arc<crate::state::SessionEntry>,
    driver: &'a dyn dbine_driver::Driver,
    target_ref: &'a ObjectRef,
    target: &'a Target,
    columns: &'a [String],
    types: &'a [(String, String)],
    keys: &'a KeyCols,
    mode: WriteMode,
    batch: usize,
}

impl Matching<'_> {
    /// The engine's own write by mode (`Session::write_rows`): the rows go
    /// as cells, typed by the target's columns; the counts are the
    /// engine's.
    async fn by_engine(
        &self,
        source: &mut FileRows,
        pick: &(dyn Fn(Vec<Value>) -> Vec<Value> + Sync),
        emit: &(dyn Fn(u64, Option<Counts>) + Sync),
    ) -> CommandResult<Counts> {
        let spec = WriteSpec {
            table: self.target_ref.clone(),
            columns: self.columns.to_vec(),
            key: self.keys.names.clone(),
            mode: self.mode,
        };
        spec.check()
            .map_err(|e| CommandError::BadRequest(e.to_string()))?;
        let cells: Vec<TransferColumn> = self
            .columns
            .iter()
            .map(|c| TransferColumn {
                name: c.clone(),
                type_name: type_of(self.types, c),
                nullable: true,
            })
            .collect();
        let failed: Arc<(tokio::sync::Notify, std::sync::Mutex<Option<String>>)> =
            Arc::new((tokio::sync::Notify::new(), std::sync::Mutex::new(None)));
        let read = AtomicU64::new(0);
        let mut src = FileBatches {
            rows: source,
            pick,
            keys: self.keys,
            batch: self.batch.clamp(100, 10_000),
            read: &read,
            failed: failed.clone(),
        };
        let last = std::sync::Mutex::new(Instant::now());
        let on_progress = |n: u64| {
            if let Ok(mut l) = last.lock() {
                if l.elapsed() >= PROGRESS_EVERY {
                    *l = Instant::now();
                    emit(n, None);
                }
            }
        };
        let mut s = self.entry.session.lock().await;
        let r: Option<dbine_driver::Result<WriteResult>> = tokio::select! {
            r = s.write_rows(&spec, &cells, &mut src, &on_progress) => Some(r),
            _ = failed.0.notified() => None,
            _ = self.entry.cancel.notified() => Some(Err(dbine_driver::Error::Cancelled)),
        };
        drop(s);
        let total = read.load(Ordering::Relaxed);
        let lost = |what: String| {
            if self.driver.atomic_writes() {
                format!("No se escribió nada: la tabla quedó como estaba. {what}")
            } else {
                what
            }
        };
        match r {
            Some(Ok(w)) => Ok(Counts {
                inserted: w.inserted,
                updated: w.updated,
                skipped: total.saturating_sub(w.inserted + w.updated),
            }),
            Some(Err(dbine_driver::Error::Cancelled)) => Err(CommandError::Cancelled),
            Some(Err(e)) => Err(CommandError::Sql(lost(e.to_string()))),
            None => {
                let e = failed
                    .1
                    .lock()
                    .ok()
                    .and_then(|g| g.clone())
                    .unwrap_or_default();
                Err(CommandError::BadRequest(lost(e)))
            }
        }
    }

    /// Keys looked up by DBine, batch by batch: the existing rows go to the
    /// driver's update script, the new ones to its insert script, in one
    /// transaction per batch where the engine has them. The counts come
    /// from the lookup.
    async fn by_lookup(
        &self,
        source: &mut FileRows,
        pick: &(dyn Fn(Vec<Value>) -> Vec<Value> + Sync),
        emit: &(dyn Fn(u64, Option<Counts>) + Sync),
    ) -> CommandResult<Counts> {
        let typed = typed_scripts::of_describe(
            self.driver.info().id,
            self.types.iter().map(|(n, t)| (n.as_str(), t.as_str())),
        );
        let transactional = self.driver.supports_manual_transactions();
        let mut counts = Counts::default();
        let mut rows = 0u64;
        let mut last_emit = Instant::now();
        loop {
            if self.entry.cancelled.load(Ordering::SeqCst) {
                return Err(CommandError::Cancelled);
            }
            let chunk: Vec<Vec<Value>> = tokio::task::block_in_place(|| {
                source
                    .by_ref()
                    .take(self.batch)
                    .map(|r| r.map(|row| self.keys.coerce_row(pick(row))))
                    .collect::<std::io::Result<_>>()
            })
            .map_err(|e| {
                CommandError::BadRequest(format!(
                    "error leyendo el archivo (fila {}): {e}",
                    rows + 1
                ))
            })?;
            if chunk.is_empty() {
                break;
            }
            let n = chunk.len() as u64;
            let mut s = self.entry.session.lock().await;
            if transactional {
                s.set_autocommit(false).await?;
            }
            let res = self.lookup_batch(&mut s, &typed, chunk).await;
            if transactional {
                let end = match &res {
                    Ok(_) => s.commit().await,
                    Err(_) => s.rollback().await,
                };
                let back = s.set_autocommit(true).await;
                if res.is_ok() {
                    end?;
                    back?;
                }
            }
            drop(s);
            match res {
                Ok(c) => {
                    counts.inserted += c.inserted;
                    counts.updated += c.updated;
                    counts.skipped += c.skipped;
                }
                Err(CommandError::Cancelled) => return Err(CommandError::Cancelled),
                Err(e) => {
                    let mut msg = format!("filas {}–{}: {e}", rows + 1, rows + n);
                    if counts.inserted + counts.updated > 0 {
                        msg.push_str(&format!(
                            " (ya se habían insertado {} y actualizado {}, que quedan)",
                            counts.inserted, counts.updated
                        ));
                    }
                    return Err(CommandError::Sql(msg));
                }
            }
            rows += n;
            if last_emit.elapsed() >= PROGRESS_EVERY {
                last_emit = Instant::now();
                emit(rows, Some(counts));
            }
        }
        Ok(counts)
    }

    /// One batch: its keys looked up, then the updates and the inserts.
    async fn lookup_batch(
        &self,
        s: &mut Box<dyn dbine_driver::Session>,
        typed: &[dbine_driver::ResultColumn],
        chunk: Vec<Vec<Value>>,
    ) -> CommandResult<Counts> {
        let tuples: Vec<Vec<Value>> = chunk.iter().map(|r| self.keys.values(r)).collect();
        let found = import_match::lookup(
            s,
            self.entry,
            self.driver,
            self.target_ref,
            self.keys,
            &tuples,
        )
        .await?;
        let chunk = vectors::script_rows(&self.target.vector_at, chunk);
        let split = import_match::split(self.mode, chunk, found);
        let counts = Counts {
            inserted: split.insert.len() as u64,
            updated: split.update.len() as u64,
            skipped: split.skipped,
        };
        if !split.update.is_empty() {
            let changes: Vec<dbine_driver::RowChange> = split
                .update
                .into_iter()
                .map(|(row, old)| import_match::row_change(self.columns, self.keys, &row, old))
                .collect();
            let script = typed_scripts::update(self.driver, self.target_ref, &changes, typed)?;
            run_script(s, self.entry, &script).await?;
        }
        if !split.insert.is_empty() {
            let script =
                self.target
                    .script(self.driver, self.target_ref, self.columns, split.insert)?;
            run_script(s, self.entry, &script).await?;
        }
        Ok(counts)
    }
}

/// A script on the import's session, stopping on `cancel_query`; an error
/// the outcome records is an error too.
async fn run_script(
    s: &mut Box<dyn dbine_driver::Session>,
    entry: &crate::state::SessionEntry,
    sql: &str,
) -> CommandResult<()> {
    let mut out = QueryOutcome::default();
    tokio::select! {
        r = s.execute(sql, 1, &mut out) => r.map_err(CommandError::from)?,
        _ = entry.cancel.notified() => return Err(CommandError::Cancelled),
    }
    match out
        .error
        .take()
        .or_else(|| out.errors.first().map(|e| e.message.clone()))
    {
        Some(e) => Err(CommandError::Sql(e)),
        None => Ok(()),
    }
}

/// A target column's native type (`""` when the target doesn't say).
fn type_of(types: &[(String, String)], column: &str) -> String {
    types
        .iter()
        .find(|(n, _)| n == column)
        .or_else(|| types.iter().find(|(n, _)| n.eq_ignore_ascii_case(column)))
        .map(|(_, t)| t.clone())
        .unwrap_or_default()
}

/// The file's rows as the batches `Session::write_rows` reads: picked into
/// the target's columns, the key's values as its columns take them. A read
/// that fails never ends the source (that would let the write commit what
/// it has): it raises `failed` and waits, and the write is dropped.
struct FileBatches<'a> {
    rows: &'a mut FileRows,
    pick: &'a (dyn Fn(Vec<Value>) -> Vec<Value> + Sync),
    keys: &'a KeyCols,
    batch: usize,
    read: &'a AtomicU64,
    failed: Arc<(tokio::sync::Notify, std::sync::Mutex<Option<String>>)>,
}

#[dbine_driver::async_trait]
impl BatchSource for FileBatches<'_> {
    async fn next(&mut self) -> Option<RowBatch> {
        let (rows, pick, keys, batch) = (&mut *self.rows, self.pick, self.keys, self.batch);
        let got: std::io::Result<Vec<Vec<Value>>> = tokio::task::block_in_place(|| {
            rows.by_ref()
                .take(batch)
                .map(|r| r.map(|row| keys.coerce_row(pick(row))))
                .collect()
        });
        match got {
            Ok(rows) if rows.is_empty() => None,
            Ok(rows) => {
                self.read.fetch_add(rows.len() as u64, Ordering::Relaxed);
                let mut b = RowBatch {
                    rows: Vec::with_capacity(rows.len()),
                    bytes: 0,
                };
                for row in rows {
                    let cells: Vec<Cell> = row.iter().map(Cell::from_json).collect();
                    b.bytes += cells.iter().map(Cell::size).sum::<usize>();
                    b.rows.push(cells);
                }
                Some(b)
            }
            Err(e) => {
                let at = self.read.load(Ordering::Relaxed) + 1;
                if let Ok(mut g) = self.failed.1.lock() {
                    *g = Some(format!("error leyendo el archivo (fila {at}): {e}"));
                }
                self.failed.0.notify_one();
                std::future::pending::<()>().await;
                None
            }
        }
    }
}

/// The import's target columns as its insert scripts write them.
struct Target {
    /// Which of the columns are dense vector columns: the file's vectors
    /// (JSON-array text, or arrays) reach the script as arrays.
    vector_at: Vec<bool>,
    /// The target's columns with their types (as it describes them, or as
    /// the import creates them): the insert script writes each value as
    /// its column takes it.
    typed: Vec<dbine_driver::ResultColumn>,
}

impl Target {
    /// The target `columns` by the table's `types` (name, native type) on
    /// `driver_id`'s engine.
    fn new(driver_id: &str, columns: &[String], types: &[(String, String)]) -> Target {
        Target {
            vector_at: vector_targets(columns, types, |t| {
                vectors::of_type(driver_id, t).is_some_and(|m| !m.sparse)
            }),
            typed: typed_scripts::of_describe(
                driver_id,
                types.iter().map(|(n, t)| (n.as_str(), t.as_str())),
            ),
        }
    }

    /// A batch of the file's rows (in `columns`' order) as `driver`'s insert
    /// script into `target`, typed by the target's columns.
    fn script(
        &self,
        driver: &dyn dbine_driver::Driver,
        target: &ObjectRef,
        columns: &[String],
        chunk: Vec<Vec<Value>>,
    ) -> dbine_driver::Result<String> {
        let chunk = vectors::script_rows(&self.vector_at, chunk);
        typed_scripts::insert(driver, target, columns, &self.typed, &chunk)
    }
}

/// Which of the import's target `columns` are vector columns, by the
/// target table's `types` (name, native type; names compared ignoring
/// case).
fn vector_targets(
    columns: &[String],
    types: &[(String, String)],
    is_vector: impl Fn(&str) -> bool,
) -> Vec<bool> {
    columns
        .iter()
        .map(|c| {
            types
                .iter()
                .find(|(n, _)| n == c)
                .or_else(|| types.iter().find(|(n, _)| n.eq_ignore_ascii_case(c)))
                .is_some_and(|(_, t)| is_vector(t))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vector_columns_of_the_target_take_arrays() {
        let d = crate::commands::vectors::tests::WithVectors;
        let is_vector = |t: &str| crate::commands::vectors::of_type_in(&d, t).is_some();
        let columns = vec![
            "id".to_string(),
            "Embedding".to_string(),
            "note".to_string(),
        ];
        let types = vec![
            ("id".to_string(), "integer".to_string()),
            ("embedding".to_string(), "vector(3)".to_string()),
            ("note".to_string(), "text".to_string()),
        ];
        let at = vector_targets(&columns, &types, is_vector);
        assert_eq!(at, [false, true, false]);
        // CSV gives text, JSON arrays; both reach the script as arrays. A
        // text column with an array's text stays text.
        let chunk = vec![
            vec![json!("1"), json!("[1, 2.5, -3]"), json!("[1,2]")],
            vec![json!("2"), json!([0.5, 1, 0]), json!(null)],
            vec![json!("3"), json!(""), json!("x")],
        ];
        assert_eq!(
            vectors::script_rows(&at, chunk),
            vec![
                vec![json!("1"), json!([1.0, 2.5, -3.0]), json!("[1,2]")],
                vec![json!("2"), json!([0.5, 1, 0]), json!(null)],
                vec![json!("3"), json!(""), json!("x")],
            ]
        );
        assert_eq!(vector_targets(&columns, &[], is_vector), [false; 3]);
    }

    /// A batch goes to the target driver's typed insert script, each
    /// column with the type the target describes (a vector column with its
    /// vector) and its vectors as arrays; a target that describes no
    /// columns gets the untyped script, as before.
    #[test]
    fn a_batch_is_typed_by_the_targets_columns() {
        use crate::commands::typed_scripts::tests::{table, Recorder};
        let rec = Recorder::default();
        let columns = vec!["id".to_string(), "Embedding".to_string()];
        let types = vec![
            ("id".to_string(), "integer".to_string()),
            ("embedding".to_string(), "vector(3)".to_string()),
        ];
        let target = Target::new("postgres", &columns, &types);
        assert_eq!(target.vector_at, [false, true]);
        let chunk = vec![vec![json!("1"), json!("[1, 2, 3]")]];
        target
            .script(&rec, &table("t"), &columns, chunk.clone())
            .unwrap();
        let calls = rec.take();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "insert_typed");
        let named: Vec<(&str, &str)> = calls[0]
            .1
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(named, [("id", "integer"), ("Embedding", "vector(3)")]);
        assert_eq!(calls[0].1[1].vector.as_ref().and_then(|m| m.dims), Some(3));
        assert!(calls[0].1[0].vector.is_none());

        let untyped = Target::new("postgres", &columns, &[]);
        untyped.script(&rec, &table("t"), &columns, chunk).unwrap();
        assert_eq!(rec.take()[0].0, "insert");
    }

    fn count(text: &str, delim: u8) -> u64 {
        count_records(text.as_bytes(), delim, &AtomicBool::new(false))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn counts_records_like_the_csv_reader() {
        assert_eq!(count("", b','), 0);
        assert_eq!(count("a,b\n1,2\n3,4\n", b','), 3);
        assert_eq!(count("a,b\r\n1,2\r\n3,4", b','), 3);
        // Empty lines don't count; a line with only a delimiter does.
        assert_eq!(count("a\n\n\r\nb\n,\n", b','), 3);
        // Newlines and doubled quotes inside quotes.
        assert_eq!(
            count("a,b\n\"x\ny\",2\n\"he said \"\"hi\n\"\"\",3\n", b','),
            3
        );
        // A quote in the middle of a field doesn't open quoting.
        assert_eq!(count("a\"b,c\nd,e\n", b','), 2);
        // Quotes open only after this file's delimiter.
        assert_eq!(count("a;\"x\ny\"\n", b';'), 1);
        assert_eq!(count("\u{feff}\"a\nb\",c\n", b','), 1);
    }

    #[test]
    fn stops_when_asked() {
        assert_eq!(
            count_records("a\nb\n".as_bytes(), b',', &AtomicBool::new(true)).unwrap(),
            None
        );
    }
}
