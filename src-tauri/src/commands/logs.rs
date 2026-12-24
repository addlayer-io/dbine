//! Configuración › Logs: DBine's own log files, shown inside the app for
//! support (docs/troubleshooting.md).
//!
//! The files are the ones `lib.rs` writes: `app.log.<date>` (tracing's daily
//! rolling file, every line `<timestamp> <LEVEL> <spans:> <target>: <message>`)
//! and `app.log` (the panic hook's raw `<timestamp> [PANIC] …` lines). A driver
//! host's stderr reaches the same files under the `dbine_plugin` target, as
//! `[<package>] <line>`; the UI's errors under the `ui` target.
//!
//! A file can be hundreds of MB: it is never read whole for the webview. The
//! UI asks for the tail and then for older pages (`logs_page`, backwards from
//! a byte offset) or for what was appended (`logs_since`, follow mode). Each
//! page starts and ends on whole entries: a line that isn't an entry's first
//! (a stack trace, a multi-line message) belongs to the entry above it.
//!
//! The web side names a file, never a path: only regular files directly
//! inside the log directory are read (`resolve`).

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

use crate::error::{CommandError, CommandResult};

/// Bytes read per page backwards: a few thousand lines.
const PAGE_BYTES: u64 = 256 * 1024;
/// Bytes read at most per follow poll; the rest comes in the next one.
const FOLLOW_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct LogFile {
    pub name: String,
    pub size: u64,
    /// Last write, milliseconds since the epoch.
    pub modified: Option<i64>,
    /// The file written last: the one the app is writing now.
    pub current: bool,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct LogEntry {
    /// Byte offset of the entry's first line in the file.
    pub offset: u64,
    /// The line's timestamp as written (RFC 3339, UTC).
    pub ts: Option<String>,
    /// error, warn, info, debug or trace; `None` for lines with no header
    /// (the continuation of an entry on another page).
    pub level: Option<String>,
    pub target: Option<String>,
    /// `app`, `ui` or `driver:<package>`.
    pub source: String,
    /// The first line's message (after the target).
    pub message: String,
    /// The entry exactly as in the file, every line.
    pub raw: String,
}

#[derive(Debug, Serialize)]
pub struct LogPage {
    pub entries: Vec<LogEntry>,
    /// The first byte the page covers: the next older page ends here.
    pub start: u64,
    /// The byte after the last one the page covers: follow from here.
    pub end: u64,
    /// The file's size when read.
    pub size: u64,
    /// The file is shorter than the offset asked for (replaced or
    /// truncated): read the tail again.
    pub reset: bool,
}

fn log_dir() -> CommandResult<PathBuf> {
    crate::log_dir()
        .map(Path::to_path_buf)
        .ok_or_else(|| CommandError::NotFound("la carpeta de registros no está disponible".into()))
}

fn not_a_log() -> CommandError {
    CommandError::BadRequest("ese archivo no está en la carpeta de registros".into())
}

/// The file `name` inside `dir`, or an error for anything else: a path, `..`,
/// a link, a folder, a file that doesn't exist.
pub(crate) fn resolve(dir: &Path, name: &str) -> CommandResult<PathBuf> {
    let plain = !name.is_empty()
        && !name.contains(['/', '\\', '\0'])
        && name != "."
        && name != ".."
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(_)]
        );
    if !plain {
        return Err(not_a_log());
    }
    let dir = dir.canonicalize().map_err(|_| not_a_log())?;
    let joined = dir.join(name);
    // A link is refused even when it points inside the folder.
    let meta = std::fs::symlink_metadata(&joined).map_err(|_| not_a_log())?;
    if !meta.file_type().is_file() {
        return Err(not_a_log());
    }
    let real = joined.canonicalize().map_err(|_| not_a_log())?;
    if real.parent() != Some(dir.as_path()) {
        return Err(not_a_log());
    }
    Ok(real)
}

/// The regular files of `dir`, the one written last first.
pub(crate) fn list(dir: &Path) -> std::io::Result<Vec<LogFile>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // `file_type` doesn't follow links: a link is left out.
        if name.starts_with('.') || !entry.file_type()?.is_file() {
            continue;
        }
        let meta = entry.metadata()?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        files.push(LogFile {
            name,
            size: meta.len(),
            modified,
            current: false,
        });
    }
    files.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.name.cmp(&a.name)));
    if let Some(first) = files.first_mut() {
        first.current = true;
    }
    Ok(files)
}

static HEADER: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"^(\d{4}-\d{2}-\d{2}T[0-9:.]+(?:Z|[+-]\d{2}:?\d{2})?)\s+(?:(TRACE|DEBUG|INFO|WARN|ERROR)|\[PANIC\])\s(.*)$",
    )
    .expect("header regex")
});
/// After the level: tracing's spans (`name{fields}:name:`, optional) and the
/// target. Without spans first, so `ui: a: b` reads as target `ui`.
static TARGET: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^\s*(?:(?:[\w-]+(?:\{[^}]*\})?:)+?\s)??([A-Za-z_]\w*(?:::\w+)*): ?(.*)$")
        .expect("target regex")
});

struct Header {
    ts: String,
    level: &'static str,
    target: Option<String>,
    message: String,
}

fn parse_header(line: &str) -> Option<Header> {
    let caps = HEADER.captures(line)?;
    let ts = caps[1].to_string();
    let rest = caps.get(3).map_or("", |m| m.as_str());
    let Some(level) = caps.get(2) else {
        // The panic hook's raw line: `<ts> [PANIC] panicked at …`.
        return Some(Header {
            ts,
            level: "error",
            target: Some("panic".into()),
            message: rest.trim_start().to_string(),
        });
    };
    let level = match level.as_str() {
        "ERROR" => "error",
        "WARN" => "warn",
        "INFO" => "info",
        "DEBUG" => "debug",
        _ => "trace",
    };
    let (target, message) = match TARGET.captures(rest) {
        Some(c) => (Some(c[1].to_string()), c[2].to_string()),
        None => (None, rest.trim_start().to_string()),
    };
    Some(Header {
        ts,
        level,
        target,
        message,
    })
}

fn source_of(target: Option<&str>, message: &str) -> String {
    match target {
        Some("ui") => "ui".into(),
        Some("dbine_plugin") => message
            .strip_prefix('[')
            .and_then(|m| m.split_once(']'))
            .map(|(pkg, _)| format!("driver:{pkg}"))
            .unwrap_or_else(|| "driver".into()),
        _ => "app".into(),
    }
}

/// `buf`'s lines (each with its offset in the file, `base` + its index) as
/// entries: a line with no header goes with the entry above it; at the top
/// it starts a headless entry.
fn group(buf: &[u8], base: u64) -> Vec<LogEntry> {
    let mut out: Vec<LogEntry> = Vec::new();
    let mut at = 0usize;
    while at < buf.len() {
        let end = buf[at..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| at + i);
        let raw = String::from_utf8_lossy(&buf[at..end]);
        let line = raw.strip_suffix('\r').unwrap_or(&raw);
        let offset = base + at as u64;
        match parse_header(line) {
            Some(h) => out.push(LogEntry {
                offset,
                source: source_of(h.target.as_deref(), &h.message),
                ts: Some(h.ts),
                level: Some(h.level.into()),
                target: h.target,
                message: h.message,
                raw: line.to_string(),
            }),
            None => match out.last_mut() {
                Some(e) => {
                    e.raw.push('\n');
                    e.raw.push_str(line);
                }
                None => out.push(LogEntry {
                    offset,
                    ts: None,
                    level: None,
                    target: None,
                    source: "app".into(),
                    message: line.to_string(),
                    raw: line.to_string(),
                }),
            },
        }
        at = end + 1;
    }
    out
}

fn read_range(file: &mut std::fs::File, from: u64, len: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(from))?;
    let mut buf = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut buf)?;
    Ok(buf)
}

/// The page that ends at `before` (the end of the file when `None`), about
/// `max` bytes, starting on an entry's first line when there is one.
pub(crate) fn page_before(path: &Path, before: Option<u64>, max: u64) -> std::io::Result<LogPage> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    if before.is_some_and(|b| b > size) {
        return Ok(LogPage {
            entries: Vec::new(),
            start: size,
            end: size,
            size,
            reset: true,
        });
    }
    let mut end = before.unwrap_or(size);
    let from = end.saturating_sub(max.max(1));
    // One byte more before `from`: whether `from` starts a line.
    let read_from = from.saturating_sub(1);
    let mut buf = read_range(&mut file, read_from, end - read_from)?;
    // The tail: a line still being written is left for follow mode.
    if before.is_none() {
        if let Some(i) = buf.iter().rposition(|&b| b == b'\n') {
            if read_from + i as u64 + 1 > from {
                buf.truncate(i + 1);
                end = read_from + buf.len() as u64;
            }
        }
    }
    let mut skip = 0usize;
    if from > 0 {
        // The page starts mid-line: that line is the older page's.
        skip = match buf.iter().position(|&b| b == b'\n') {
            Some(i) => i + 1,
            // One line longer than the page: shown in pieces.
            None => 1,
        };
        // Lines that continue an older entry go with it, unless no entry
        // starts in the page at all (a trace longer than the page).
        let mut at = skip;
        while at < buf.len() {
            let e = buf[at..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(buf.len(), |i| at + i);
            let line = String::from_utf8_lossy(&buf[at..e]);
            if parse_header(line.trim_end_matches('\r')).is_some() {
                skip = at;
                break;
            }
            at = e + 1;
        }
    }
    let start = read_from + skip as u64;
    let body = &buf[skip..];
    let body = body.strip_suffix(b"\n").unwrap_or(body);
    Ok(LogPage {
        entries: group(body, start),
        start,
        end,
        size,
        reset: false,
    })
}

/// What was appended after `after`: whole lines only, about `max` bytes.
/// The first entry is headless when its lines continue the last one shown.
pub(crate) fn page_after(path: &Path, after: u64, max: u64) -> std::io::Result<LogPage> {
    let mut file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    if after > size {
        return Ok(LogPage {
            entries: Vec::new(),
            start: size,
            end: size,
            size,
            reset: true,
        });
    }
    let len = (size - after).min(max.max(1));
    let mut buf = read_range(&mut file, after, len)?;
    match buf.iter().rposition(|&b| b == b'\n') {
        Some(i) => buf.truncate(i + 1),
        // A line longer than `max`: in pieces.
        None if len == max => {}
        // A line still being written: next time.
        None => buf.clear(),
    }
    let end = after + buf.len() as u64;
    let body = buf.strip_suffix(b"\n").unwrap_or(&buf);
    Ok(LogPage {
        entries: group(body, after),
        start: after,
        end,
        size,
        reset: false,
    })
}

/// Every regular file of `dir` into the zip `dest`.
pub(crate) fn zip_all(dir: &Path, dest: &Path) -> std::io::Result<()> {
    let files = list(dir)?;
    let out = std::fs::File::create(dest)?;
    let dest_real = dest.canonicalize().ok();
    let mut zip = zip::ZipWriter::new(out);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    for f in files {
        let path = dir.join(&f.name);
        // The zip itself, when it was saved inside the folder.
        if path.canonicalize().ok() == dest_real {
            continue;
        }
        let Ok(mut src) = std::fs::File::open(&path) else {
            continue;
        };
        zip.start_file(f.name.as_str(), options)
            .map_err(std::io::Error::other)?;
        std::io::copy(&mut src, &mut zip)?;
    }
    zip.finish().map_err(std::io::Error::other)?.flush()
}

fn read_failed(e: std::io::Error) -> CommandError {
    CommandError::Internal(format!("no se pudo leer el registro: {e}"))
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CommandError::Internal(e.to_string()))?
}

/// The log files, the one written last first.
#[tauri::command]
pub async fn logs_list() -> CommandResult<Vec<LogFile>> {
    let dir = log_dir()?;
    blocking(move || list(&dir).map_err(read_failed)).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageArgs {
    pub file: String,
    /// The page ends here; the file's tail when absent.
    #[serde(default)]
    pub before: Option<u64>,
}

/// A page of `file` read backwards: the tail, then older pages.
#[tauri::command(rename_all = "camelCase")]
pub async fn logs_page(args: PageArgs) -> CommandResult<LogPage> {
    let dir = log_dir()?;
    blocking(move || {
        let path = resolve(&dir, &args.file)?;
        page_before(&path, args.before, PAGE_BYTES).map_err(read_failed)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SinceArgs {
    pub file: String,
    pub after: u64,
}

/// What `file` got after `after` (follow mode).
#[tauri::command(rename_all = "camelCase")]
pub async fn logs_since(args: SinceArgs) -> CommandResult<LogPage> {
    let dir = log_dir()?;
    blocking(move || {
        let path = resolve(&dir, &args.file)?;
        page_after(&path, args.after, FOLLOW_BYTES).map_err(read_failed)
    })
    .await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportArgs {
    /// One file, copied as it is; every file in a zip when absent.
    #[serde(default)]
    pub file: Option<String>,
    /// Chosen by the user in the native save dialog.
    pub path: String,
}

/// "Exportar…": the whole file (not only what the screen loaded), or every
/// log file as a zip.
#[tauri::command(rename_all = "camelCase")]
pub async fn logs_export(args: ExportArgs) -> CommandResult<()> {
    let dir = log_dir()?;
    blocking(move || {
        let dest = PathBuf::from(&args.path);
        let failed = |e: std::io::Error| {
            CommandError::Internal(format!("no se pudo exportar el registro: {e}"))
        };
        match args.file {
            Some(name) => {
                let src = resolve(&dir, &name)?;
                std::fs::copy(src, &dest).map(|_| ()).map_err(failed)
            }
            None => zip_all(&dir, &dest).map_err(failed),
        }
    })
    .await
}

/// "Abrir carpeta": the log folder in the system's file manager.
#[tauri::command]
pub async fn logs_open_folder(app: AppHandle) -> CommandResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let dir = log_dir()?;
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| CommandError::Internal(e.to_string()))
}

#[cfg(test)]
#[path = "logs_tests.rs"]
mod tests;
