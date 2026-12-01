//! Data compare over whole tables (docs/data-compare.md, issue #88).
//!
//! Each side is read whole with its driver's batched read
//! ([`Session::read_batches`], the one table copies use: cursors, scrolls
//! and paging where the engine has them, never one huge `LIMIT`), in no
//! particular order, both sides at once, each on its own session. The
//! compared columns are known before reading (from each side's catalog), so
//! every row is projected to them (the key first) as it arrives.
//!
//! - While both sides are small (each under [`Options::in_memory_rows`] and
//!   [`Options::in_memory_bytes`]) the projected rows stay in memory and are
//!   compared there, as before.
//! - Once a side passes either, the rows of both sides go to a scratch
//!   DuckDB on disk (`local_duckdb`: encrypted file and temp files,
//!   extensions off, configuration locked), with a key made for this compare
//!   and kept in memory only. It starts opening at half the limits, so the
//!   reads rarely wait for it. Each row goes as a 128-bit hash of its
//!   canonical key (`k1`, `k2`: what rows are matched, counted and grouped
//!   by, so a key as long as a text column still fits DuckDB's memory,
//!   issue #107), an order key for the lists (`o`), a 128-bit hash of its
//!   canonical values (`h1`, `h2`) and the row itself as JSON text (`v`, an
//!   exact round trip). The counts come from one join over the whole tables;
//!   only the rows that differ come back, up to [`Options::max_diff_rows`]
//!   in key order (picked without sorting whole order keys,
//!   [`Scratch::cut`]), and the scratch files are deleted when the compare
//!   ends, however it ends. Asked for (issue #115), the equal rows come back
//!   the same way, up to [`Options::max_equal_rows`], after the differences.
//!
//! A read waits (its sink blocks) while the scratch DuckDB opens and while
//! the loader is behind. That wait never holds a driver host's reader
//! thread: a host's batches reach the sink on the task that reads
//! (`RemoteSession::read_batches`), with the host's window as the
//! backpressure, so the scratch DuckDB's replies, on the same host or not,
//! keep coming. A query's rows come through `execute`'s row sink, which
//! has no window: they queue for the task that reads, a bounded queue
//! ([`Relay`]) that holds the host's reader thread when full, except on the
//! DuckDB host, where a result that far ahead stops the compare instead.
//!
//! Both paths give the same result: the same equality ([`canon`]), the first
//! row read of a repeated key compared, and the lists in the same key order.
//!
//! A query compare (`data_compare_query`) runs on the same machinery
//! ([`compare_with`]): each side reads a query's whole result instead of a
//! table ([`Read::Query`]), its columns are paired by the user rather than
//! by name ([`Pairs`]), and its values compare by looser [`Rules`] (a
//! tolerance on numbers, NULL as BLANK…), which the scratch DuckDB applies
//! too, from a few columns more per compared column.

use super::{as_bool, canon, is_bool_type, sort_value, ChangedRow, Counts, SortValue};
use crate::commands::vectors;
use crate::error::{CommandError, CommandResult};
use crate::local_duckdb;
use dbine_driver::transfer::{BatchSource, Cell, LoadSpec, RowBatch, TransferColumn};
use dbine_driver::{
    BatchSink, ColumnInfo, Driver, ObjectRef, QueryOutcome, ReadSpec, ResultColumn, RowSink,
    RowSinkRef, Session, VectorElement,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

/// Rows per batch handed to the scratch DuckDB…
const BATCH_ROWS: usize = 1_000;
/// …or bytes, whichever comes first.
const BATCH_BYTES: usize = 8 << 20;
/// Bytes handed to the loader and not yet taken: past this, the reads wait
/// for it (a fast source doesn't fill the memory faster than DuckDB writes).
const QUEUE_BYTES: u64 = 64 << 20;
/// The scratch database's file and the alias it's attached as.
const FILE: &str = "compare.duckdb";
/// What the scratch DuckDB may hold in memory; past it, it works on its
/// encrypted temp files.
pub(crate) const MEMORY_LIMIT: &str = "512MB";
/// [`MEMORY_LIMIT`] in MB.
const MEMORY_MB: usize = 512;
const ALIAS: &str = "cmp";

/// Memory each of the scratch DuckDB's threads gets, at least: DuckDB
/// splits its memory among its threads, and a share too small runs out
/// even where the work fits.
const MB_PER_THREAD: usize = 64;

/// The scratch DuckDB's memory and threads. Without [`Layout`] columns, a
/// table compare's or an exact query compare's, its joins carry a few
/// hashes a row, but each thread still needs its share of the memory: over
/// 4,000,000 rows on one side and 8,000,000 on the other, 512 MB held 16
/// threads and ran out from 24 on. So [`MEMORY_LIMIT`] and a thread per
/// [`MB_PER_THREAD`] (8), fewer on a machine with fewer cores. With them (a
/// query compare with a tolerance or NULL as BLANK keeps three columns per
/// compared column) the joins carry wide rows, and DuckDB needs memory per
/// thread for them: 60 such columns over 3,000,000 rows a side ran out of
/// 512 MB from 4 threads on (the DBA's "failed to pin block"), 200 needed
/// 1 GB on one thread. So one thread, and memory that grows with the
/// columns, up to 2 GB; past that DuckDB works on its temp files.
fn resources(layout: Option<&Layout>) -> (String, Option<usize>) {
    match layout {
        None => {
            let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
            (
                MEMORY_LIMIT.to_string(),
                Some((MEMORY_MB / MB_PER_THREAD).clamp(1, cores)),
            )
        }
        Some(l) => (
            format!("{}MB", (512 + 5 * l.values.len()).min(2048)),
            Some(1),
        ),
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// Control: cancel and stop

/// A compare's stop switch: the user's Cancelar ([`Ctl::cancel`]) or a
/// failure that makes going on pointless ([`Ctl::fail`]). Stopping runs the
/// stoppers (the reads' `cancel_session`, the scratch DuckDB's interrupter)
/// and wakes every wait.
#[derive(Default)]
pub(crate) struct Ctl {
    stopped: AtomicBool,
    notify: Notify,
    stoppers: Mutex<Vec<Arc<dyn Fn() + Send + Sync>>>,
    failure: Mutex<Option<CommandError>>,
}

impl Ctl {
    /// The user's Cancelar: the compare returns `Cancelled`.
    pub(crate) fn cancel(&self) {
        self.stop(None);
    }

    /// Stop because of `why`, which the compare then returns (unless it was
    /// already stopped).
    pub(crate) fn fail(&self, why: CommandError) {
        self.stop(Some(why));
    }

    fn stop(&self, why: Option<CommandError>) {
        if let Some(e) = why {
            let mut f = lock(&self.failure);
            if f.is_none() && !self.is_stopped() {
                *f = Some(e);
            }
        }
        self.stopped.store(true, Ordering::SeqCst);
        let stoppers = lock(&self.stoppers).clone();
        for s in stoppers {
            s();
        }
        self.notify.notify_waiters();
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Something to run on a stop (right away if it already stopped).
    pub(crate) fn add_stopper(&self, f: Arc<dyn Fn() + Send + Sync>) {
        lock(&self.stoppers).push(f.clone());
        if self.is_stopped() {
            f();
        }
    }

    /// Resolves once stopped.
    pub(crate) async fn stopped(&self) {
        loop {
            let n = self.notify.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.is_stopped() {
                return;
            }
            n.await;
        }
    }

    /// What a stopped compare returns.
    pub(crate) fn error(&self) -> CommandError {
        lock(&self.failure)
            .clone()
            .unwrap_or(CommandError::Cancelled)
    }
}

// ---------------------------------------------------------------------------
// Inputs and outputs

pub(crate) struct Options {
    /// Rows of a side kept in memory…
    pub in_memory_rows: usize,
    /// …and their estimated bytes: past either, both sides go to DuckDB.
    pub in_memory_bytes: usize,
    /// Differing rows brought back (all kinds together); the counts are
    /// exact past it.
    pub max_diff_rows: usize,
    /// Equal rows brought back, the first in key order (issue #115); 0:
    /// they aren't listed, only counted.
    pub max_equal_rows: usize,
    /// Where the scratch DuckDBs go (each in a folder of its own). `None`:
    /// a compare that needs one fails.
    pub scratch: Option<PathBuf>,
    /// The DuckDB driver the scratch database opens on. `None`: the app's
    /// own ([`local_duckdb::open_session`]); a test passes a driver served
    /// by a host process.
    pub duckdb: Option<Arc<dyn Driver>>,
}

/// What to compare: the key, the columns asked for (empty: all both sides
/// have) and each side's columns from its catalog (names, types, booleans).
#[derive(Default)]
pub(crate) struct Input {
    pub key: Vec<String>,
    pub wanted: Vec<String>,
    pub cols: [Vec<ColumnInfo>; 2],
    /// Each side's dense vector columns (lower-case names) and their
    /// numbers' type, from its catalog: their cells compare by value
    /// ([`vectors::compared`]). A query's result says its own as it begins.
    pub vectors: [HashMap<String, VectorElement>; 2],
}

/// One side of a compare: its session and table.
pub(crate) struct Side<'a> {
    pub session: &'a mut dyn Session,
    pub object: &'a ObjectRef,
}

/// What a side of [`compare_with`] reads: a table whole, with its driver's
/// batched read, or the whole result of a query, streamed by `execute`
/// (never only the rows a grid would show).
#[derive(Clone, Copy)]
pub(crate) enum Read<'a> {
    Table(&'a ObjectRef),
    Query(&'a str),
}

/// One side of [`compare_with`]: its session and what it reads.
pub(crate) struct Source<'a> {
    pub session: &'a mut dyn Session,
    pub read: Read<'a>,
    /// A query's rows that arrive off the runtime (a driver host's reader
    /// thread) may be held there while the compare catches up ([`Relay`]).
    /// `false` when that thread also brings the scratch DuckDB's replies (a
    /// side on the DuckDB host, `duckdb` or `duckdb_files`): holding it
    /// there would wait forever, so a result that runs too far ahead is
    /// refused instead. A table's batched read has the host's window and
    /// doesn't use it.
    pub hold: bool,
}

impl<'a> From<Side<'a>> for Source<'a> {
    fn from(s: Side<'a>) -> Source<'a> {
        Source {
            session: s.session,
            read: Read::Table(s.object),
            hold: true,
        }
    }
}

/// How values are matched and compared. The table compare's ([`Exact`]):
/// keys and values by their canonical form ([`canon`]), one hash per row
/// in the scratch DuckDB. Looser rules (a query compare's tolerance on
/// numbers, NULL as BLANK…) keep a few more cells per compared column
/// there ([`Rules::columns`]) and say in SQL what the hashes alone can't
/// ([`Rules::same_sql`]); both paths then agree with [`Rules::same`].
pub(crate) trait Rules: Send + Sync {
    /// A key column's value as rows are matched by it.
    fn key(&self, v: &Value) -> String {
        canon(v)
    }
    /// Whether a compared column's two values are the same. Values with
    /// the same canonical form must be (equal hashes decide first).
    fn same(&self, l: &Value, r: &Value) -> bool {
        canon(l) == canon(r)
    }
    /// A compared value as the row hashes take it: two values whose forms
    /// are equal must be the same. When sameness is exactly equal forms the
    /// hashes decide alone and the scratch table keeps no [`Rules::columns`].
    fn form(&self, v: &Value) -> String {
        canon(v)
    }
    /// The scratch table's columns kept per compared non-key column
    /// (suffix, DuckDB type); none: the hashes decide.
    fn columns(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// A value's cells for [`Rules::columns`], in their order.
    fn cells(&self, _v: &Value) -> Vec<Cell> {
        Vec::new()
    }
    /// SQL that says, never NULL, whether compared column `i`'s values are
    /// the same on the views `l` and `r` (its cells are `l.<suffix><i>`…),
    /// exactly as [`Rules::same`] does.
    fn same_sql(&self, _i: usize) -> String {
        "false".into()
    }
    /// Whether a row found on one side only is the same as the row the
    /// other side left out, by its compared non-key `values` (never when
    /// there are none): a query compare's NULL as BLANK, since DAX leaves
    /// out the rows whose measures are all BLANK.
    fn lone_same(&self, _values: &[Value]) -> bool {
        false
    }
    /// SQL that says, never NULL, what [`Rules::lone_same`] says of compared
    /// column `i` on view `view` (`l` or `r`); every compared non-key column
    /// has to say so. `None`: never the same.
    fn lone_same_sql(&self, _view: &str, _i: usize) -> Option<String> {
        None
    }
}

/// The table compare's rules: canonical values, hashes decide.
pub(crate) struct Exact;

impl Rules for Exact {}

/// The compared columns given as (left, right) pairs, the key's first: a
/// query's columns needn't share names (DAX's `Date[Year]` against SQL's
/// `year`).
pub(crate) struct Pairs {
    pub columns: Vec<(String, String)>,
    pub nk: usize,
}

/// How [`compare_with`] pairs columns and compares values.
pub(crate) struct How {
    /// `None`: by name, from [`Input::key`] and [`Input::wanted`].
    pub pairs: Option<Pairs>,
    pub rules: Arc<dyn Rules>,
}

impl Default for How {
    fn default() -> How {
        How {
            pairs: None,
            rules: Arc::new(Exact),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    Reading,
    /// A read waits while the scratch DuckDB opens.
    Preparing,
    Comparing,
    LoadingDifferences,
    /// The equal rows, when they're listed (after the differences).
    LoadingEqual,
}

impl Phase {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Phase::Reading => "reading",
            Phase::Preparing => "preparing",
            Phase::Comparing => "comparing",
            Phase::LoadingDifferences => "loading_differences",
            Phase::LoadingEqual => "loading_equal",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Progress {
    /// Rows read on each side.
    pub rows: [u64; 2],
    pub phase: Phase,
    /// Differing rows brought back so far (while loading them).
    pub differences: u64,
}

/// Which columns are compared, by their name on each side.
#[derive(Debug)]
pub(crate) struct Projection {
    /// (left name, right name) of each compared column, the key first, in
    /// the left's order.
    pub columns: Vec<(String, String)>,
    pub nk: usize,
    /// Per side: the compared columns that hold booleans.
    bools: [Vec<bool>; 2],
    /// Per side: the compared columns that hold dense vectors by its
    /// catalog, with their numbers' type.
    vectors: [Vec<Option<VectorElement>>; 2],
    /// How each compared column's values compare when either side's
    /// catalog says it holds dense vectors ([`vectors::pair_precision`]):
    /// both sides' cells as compared, at the lower precision of the two.
    precision: Vec<Option<vectors::Precision>>,
    pub only_left_columns: Vec<String>,
    pub only_right_columns: Vec<String>,
}

/// Per side, each compared column's vector element when its catalog says
/// it holds dense vectors.
fn vector_columns(input: &Input, columns: &[(String, String)]) -> [Vec<Option<VectorElement>>; 2] {
    let of = |side: usize, name: &str| input.vectors[side].get(&name.to_lowercase()).copied();
    [
        columns.iter().map(|c| of(0, &c.0)).collect(),
        columns.iter().map(|c| of(1, &c.1)).collect(),
    ]
}

/// Each compared column's [`vectors::pair_precision`], from both sides'
/// elements.
fn pair_precisions(
    l: &[Option<VectorElement>],
    r: &[Option<VectorElement>],
) -> Vec<Option<vectors::Precision>> {
    (0..l.len().max(r.len()))
        .map(|i| vectors::pair_precision(l.get(i).copied().flatten(), r.get(i).copied().flatten()))
        .collect()
}

impl Projection {
    /// The columns both sides have (by name, ignoring case), the key first.
    fn new(input: &Input, lnames: &[String], rnames: &[String]) -> CommandResult<Projection> {
        let find = |names: &[String], n: &str| names.iter().position(|x| x.eq_ignore_ascii_case(n));
        let wanted: Vec<&String> = if input.wanted.is_empty() {
            lnames.iter().collect()
        } else {
            input.wanted.iter().collect()
        };
        let mut columns: Vec<(String, String)> = Vec::new();
        for k in &input.key {
            let (Some(li), Some(ri)) = (find(lnames, k), find(rnames, k)) else {
                return Err(CommandError::BadRequest(format!(
                    "la columna clave «{k}» no está en las dos tablas"
                )));
            };
            columns.push((lnames[li].clone(), rnames[ri].clone()));
        }
        for n in wanted {
            if input.key.iter().any(|k| k.eq_ignore_ascii_case(n)) {
                continue;
            }
            if let (Some(li), Some(ri)) = (find(lnames, n), find(rnames, n)) {
                if !columns.iter().any(|c| c.0 == lnames[li]) {
                    columns.push((lnames[li].clone(), rnames[ri].clone()));
                }
            }
        }
        let booleans = |cols: &[ColumnInfo], name: &str| {
            cols.iter()
                .any(|c| c.name.eq_ignore_ascii_case(name) && is_bool_type(&c.data_type))
        };
        let bools = [
            columns
                .iter()
                .map(|c| booleans(&input.cols[0], &c.0))
                .collect(),
            columns
                .iter()
                .map(|c| booleans(&input.cols[1], &c.1))
                .collect(),
        ];
        let vectors = vector_columns(input, &columns);
        let precision = pair_precisions(&vectors[0], &vectors[1]);
        Ok(Projection {
            nk: input.key.len(),
            only_left_columns: lnames
                .iter()
                .filter(|n| find(rnames, n).is_none())
                .cloned()
                .collect(),
            only_right_columns: rnames
                .iter()
                .filter(|n| find(lnames, n).is_none())
                .cloned()
                .collect(),
            columns,
            bools,
            vectors,
            precision,
        })
    }

    /// The columns as paired (the key's first): each name must be among
    /// its side's (ignoring case), and a left column is compared once.
    fn paired(
        input: &Input,
        pairs: &Pairs,
        lnames: &[String],
        rnames: &[String],
    ) -> CommandResult<Projection> {
        let find = |names: &[String], n: &str| {
            names
                .iter()
                .position(|x| x == n)
                .or_else(|| names.iter().position(|x| x.eq_ignore_ascii_case(n)))
        };
        if pairs.nk == 0 || pairs.nk > pairs.columns.len() {
            return Err(CommandError::BadRequest(
                "elegí las columnas que identifican cada fila (la clave)".into(),
            ));
        }
        let mut columns: Vec<(String, String)> = Vec::with_capacity(pairs.columns.len());
        for (l, r) in &pairs.columns {
            let (Some(li), Some(ri)) = (find(lnames, l), find(rnames, r)) else {
                return Err(CommandError::BadRequest(format!(
                    "la columna «{l}» / «{r}» no está en los dos resultados"
                )));
            };
            if columns.iter().any(|c| c.0 == lnames[li]) {
                return Err(CommandError::BadRequest(format!(
                    "la columna «{l}» se compara dos veces"
                )));
            }
            columns.push((lnames[li].clone(), rnames[ri].clone()));
        }
        let booleans = |cols: &[ColumnInfo], name: &str| {
            cols.iter()
                .any(|c| c.name.eq_ignore_ascii_case(name) && is_bool_type(&c.data_type))
        };
        let bools = [
            columns
                .iter()
                .map(|c| booleans(&input.cols[0], &c.0))
                .collect(),
            columns
                .iter()
                .map(|c| booleans(&input.cols[1], &c.1))
                .collect(),
        ];
        let vectors = vector_columns(input, &columns);
        let precision = pair_precisions(&vectors[0], &vectors[1]);
        Ok(Projection {
            nk: pairs.nk,
            only_left_columns: lnames
                .iter()
                .filter(|n| !columns.iter().any(|c| &c.0 == *n))
                .cloned()
                .collect(),
            only_right_columns: rnames
                .iter()
                .filter(|n| !columns.iter().any(|c| &c.1 == *n))
                .cloned()
                .collect(),
            columns,
            bools,
            vectors,
            precision,
        })
    }

    /// The compared columns' names on `side`.
    fn names(&self, side: usize) -> Vec<String> {
        self.columns
            .iter()
            .map(|c| if side == 0 { c.0.clone() } else { c.1.clone() })
            .collect()
    }
}

/// A finished compare.
pub(crate) struct Compared {
    pub projection: Arc<Projection>,
    pub counts: Counts,
    pub only_left: Vec<Vec<Value>>,
    pub only_right: Vec<Vec<Value>>,
    pub changed: Vec<ChangedRow>,
    /// The first equal rows in key order, up to [`Options::max_equal_rows`]
    /// (empty when they aren't listed): the left side's values, or the
    /// right's for a row only it has that counts as the same.
    pub equal: Vec<Vec<Value>>,
    /// Rows whose key was repeated on a side (compared once).
    pub duplicate_keys: u64,
    /// More rows differ than the lists hold (the counts are exact).
    pub diff_truncated: bool,
    /// A one-column key's greatest value on each side (NULL keys aside).
    pub last_keys: Option<(Option<Value>, Option<Value>)>,
    /// The rows went through the scratch DuckDB.
    pub spilled: bool,
    /// The columns each side's query returned (empty for a table).
    pub query_columns: [Vec<ResultColumn>; 2],
}

// ---------------------------------------------------------------------------
// Rows as compared

/// A read's cell as the value compared, kept in the lists and written by
/// the sync script: [`Cell::to_json`] (the grid's shapes: decimals, dates
/// and UUIDs as text, binaries as `0x…`), without copying the text.
pub(crate) fn value_of(c: Cell) -> Value {
    match c {
        Cell::Decimal(s)
        | Cell::Text(s)
        | Cell::Date(s)
        | Cell::Time(s)
        | Cell::DateTime(s)
        | Cell::DateTimeTz(s)
        | Cell::Uuid(s) => Value::String(s),
        Cell::Json(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
        other => other.to_json(),
    }
}

/// A projected row's key as compared: the canonical values of its key
/// columns.
#[cfg(test)]
pub(crate) fn key_of(p: &[Value], nk: usize) -> String {
    key_with(&Exact, p, nk)
}

/// A projected row's key as `rules` match it.
fn key_with(rules: &dyn Rules, p: &[Value], nk: usize) -> String {
    p[..nk]
        .iter()
        .map(|v| rules.key(v))
        .collect::<Vec<_>>()
        .join("\u{1}")
}

/// The compared non-key columns that differ between two projected rows.
fn differing(rules: &dyn Rules, l: &[Value], r: &[Value], nk: usize) -> Vec<usize> {
    (nk..l.len())
        .filter(|&i| !rules.same(&l[i], r.get(i).unwrap_or(&Value::Null)))
        .collect()
}

/// Text that sorts (byte by byte) as the key's values do in the UI's sort
/// ([`sort_value`]): numbers by value, then text without case, then NULL,
/// column by column. Both paths order their lists by it (then by
/// [`key_of`]), so they cut a long list at the same row.
pub(crate) fn order_key(key: &[Value]) -> String {
    let mut o = String::new();
    for v in key {
        match sort_value(v) {
            SortValue::Number(f) => {
                // The order of `f64::total_cmp`, as an unsigned number.
                let b = f.to_bits();
                let b = if b >> 63 == 1 { !b } else { b | (1 << 63) };
                let _ = write!(o, "0{b:016x}");
            }
            SortValue::Text(t) => {
                o.push('1');
                o.extend(t.chars().map(|c| if c < '\u{2}' { '\u{2}' } else { c }));
            }
            SortValue::Null => o.push('2'),
        }
        o.push('\u{1}');
    }
    o
}

/// 128 bits of SHA-256 over a row's key as compared ([`key_with`]): what
/// the scratch DuckDB joins, counts and groups the keys by. The key's text
/// can be as long as its columns (a long `nvarchar`, several columns), and
/// DuckDB's joins and distinct counts over keys that long didn't fit its
/// memory (issue #107); 16 bytes a row always do.
fn key_hash(k: &str) -> (i64, i64) {
    let d = Sha256::digest(k.as_bytes());
    let half = |r: std::ops::Range<usize>| {
        i64::from_le_bytes(d[r].try_into().expect("8 bytes of a 32-byte digest"))
    };
    (half(0..8), half(8..16))
}

/// 128 bits of SHA-256 over the non-key values' forms ([`Rules::form`]):
/// two rows of the same key whose hashes are equal are the same, and with
/// no [`Rules::columns`] only then.
fn hash_of(p: &[Value], nk: usize, rules: &dyn Rules) -> (i64, i64) {
    let mut h = Sha256::new();
    for v in &p[nk..] {
        let c = rules.form(v);
        h.update((c.len() as u64).to_le_bytes());
        h.update(c.as_bytes());
    }
    let d = h.finalize();
    let half = |r: std::ops::Range<usize>| {
        i64::from_le_bytes(d[r].try_into().expect("8 bytes of a 32-byte digest"))
    };
    (half(0..8), half(8..16))
}

/// A projected row as the scratch table's cells: [`COLUMNS`], then what
/// `rules` keep of each compared non-key column ([`Layout`]).
fn cells(side: usize, n: u64, p: &[Value], nk: usize, rules: &dyn Rules) -> Vec<Cell> {
    let (h1, h2) = hash_of(p, nk, rules);
    let k = key_with(rules, p, nk);
    let (k1, k2) = key_hash(&k);
    let mut c = vec![
        Cell::Int(side as i64),
        Cell::Int(n as i64),
        Cell::Int(k1),
        Cell::Int(k2),
        Cell::Text(k),
        Cell::Text(order_key(&p[..nk])),
        Cell::Int(h1),
        Cell::Int(h2),
        Cell::Text(serde_json::to_string(p).unwrap_or_else(|_| "null".into())),
    ];
    if !rules.columns().is_empty() {
        for v in &p[nk..] {
            c.extend(rules.cells(v));
        }
    }
    c
}

/// The scratch table's columns past [`COLUMNS`]: what looser [`Rules`]
/// keep of each compared non-key column, and the SQL that compares rows
/// with them. The table compare has none (the hashes decide).
#[derive(Clone)]
struct Layout {
    rules: Arc<dyn Rules>,
    /// The compared non-key columns' places in a projected row.
    values: std::ops::Range<usize>,
}

impl Layout {
    fn columns(&self) -> Vec<(String, &'static str)> {
        let mut out = Vec::new();
        for i in self.values.clone() {
            for (suffix, ty) in self.rules.columns() {
                out.push((format!("{suffix}{i}"), *ty));
            }
        }
        out
    }

    /// Whether two rows of the same key are the same, over the views `l`
    /// and `r`: equal hashes, or every column the same by the rules.
    fn same_sql(&self) -> String {
        let each: Vec<String> = self
            .values
            .clone()
            .map(|i| self.rules.same_sql(i))
            .collect();
        format!("({HASHES_SAME} OR ({}))", each.join(" AND "))
    }

    /// Whether a row of view `view` (`l` or `r`) whose key the other side
    /// doesn't have counts as the same ([`Rules::lone_same`]).
    fn lone_same_sql(&self, view: &str) -> String {
        let each: Option<Vec<String>> = self
            .values
            .clone()
            .map(|i| self.rules.lone_same_sql(view, i))
            .collect();
        match each {
            Some(each) if !each.is_empty() => format!("coalesce(({}), false)", each.join(" AND ")),
            _ => "false".into(),
        }
    }
}

/// Two rows of the same key are the same by their hashes.
const HASHES_SAME: &str = "(l.h1 = r.h1 AND l.h2 = r.h2)";

/// Characters of the order key [`Scratch::cut`] sorts at a time: short
/// enough for any number of rows to sort in the scratch memory.
const CUT_WINDOW: usize = 64;

/// The two sides' rows of the same key, by its hash ([`key_hash`]).
const JOIN_ON: &str = "l.k1 = r.k1 AND l.k2 = r.k2";

/// The scratch table: the side (`s`), the order read (`n`), the key's hash
/// (`k1`, `k2`, [`key_hash`]: what rows are matched by), the key (`k`,
/// only to break ties of the order key in [`Scratch::cut`]), the order key
/// (`o`, [`order_key`]), the values' hash (`h1`, `h2`) and the row (`v`).
const COLUMNS: [(&str, &str); 9] = [
    ("s", "BIGINT"),
    ("n", "BIGINT"),
    ("k1", "BIGINT"),
    ("k2", "BIGINT"),
    ("k", "VARCHAR"),
    ("o", "VARCHAR"),
    ("h1", "BIGINT"),
    ("h2", "BIGINT"),
    ("v", "VARCHAR"),
];

// ---------------------------------------------------------------------------
// The two reads and what they share

/// One side's rows while it's read.
#[derive(Default)]
struct Buf {
    /// Projected rows in the order read, while in memory…
    rows: Vec<Vec<Value>>,
    /// …and their estimated size ([`Cell::size`] of what was read).
    bytes: usize,
    /// Rows read so far: the next row's number.
    seq: u64,
    /// Once spilling: where the rows go, and the batch being filled.
    tx: Option<mpsc::UnboundedSender<RowBatch>>,
    batch: Vec<Vec<Cell>>,
    batch_bytes: usize,
    /// The greatest non-NULL key so far (one-column keys).
    last: Option<(SortValue, Value)>,
}

struct Job {
    ctl: Arc<Ctl>,
    projection: Arc<Projection>,
    rules: Arc<dyn Rules>,
    /// The columns each side's query returned (none for tables).
    query_columns: [Mutex<Vec<ResultColumn>>; 2],
    /// Per side, a query's compared columns' dense vector elements, as its
    /// result said them as it began (`None` until then).
    query_vectors: [Mutex<Option<Vec<Option<VectorElement>>>>; 2],
    /// A query side's read is over (done or failed): its result's columns
    /// won't come any more.
    query_over: [AtomicBool; 2],
    /// Wakes a query side waiting for the other's columns.
    query_said: Notify,
    /// How a query compare's columns compare their vectors
    /// ([`vectors::pair_precision`]): decided once, as both results said
    /// their columns (or one won't), and the same for both sides.
    query_precision: OnceLock<Vec<Option<vectors::Precision>>>,
    in_memory_rows: usize,
    in_memory_bytes: usize,
    bufs: [Mutex<Buf>; 2],
    read: [AtomicU64; 2],
    phase: AtomicU8,
    /// Reads waiting for the scratch DuckDB to open.
    preparing: AtomicUsize,
    differences: AtomicU64,
    /// A side passed half the limits: the scratch DuckDB starts opening.
    spill_soon: AtomicBool,
    /// A side passed the limits: both go to DuckDB.
    spill_wanted: AtomicBool,
    /// The scratch DuckDB takes the rows now.
    installed: AtomicBool,
    reads_done: AtomicBool,
    /// The loader stopped taking batches.
    loader_gone: AtomicBool,
    queued: AtomicU64,
    /// Wakes the spiller: spill soon or wanted, reads done.
    wake: Notify,
    /// Orders `install` against `finish_reads`.
    order: Mutex<()>,
}

impl Job {
    fn new(ctl: Arc<Ctl>, projection: Arc<Projection>, opts: &Options) -> Job {
        Job {
            ctl,
            projection,
            rules: Arc::new(Exact),
            query_columns: Default::default(),
            query_vectors: Default::default(),
            query_over: Default::default(),
            query_said: Notify::new(),
            query_precision: OnceLock::new(),
            in_memory_rows: opts.in_memory_rows.max(1),
            in_memory_bytes: opts.in_memory_bytes.max(1),
            bufs: Default::default(),
            read: Default::default(),
            phase: AtomicU8::new(0),
            preparing: AtomicUsize::new(0),
            differences: AtomicU64::new(0),
            spill_soon: AtomicBool::new(false),
            spill_wanted: AtomicBool::new(false),
            installed: AtomicBool::new(false),
            reads_done: AtomicBool::new(false),
            loader_gone: AtomicBool::new(false),
            queued: AtomicU64::new(0),
            wake: Notify::new(),
            order: Mutex::new(()),
        }
    }

    fn set_phase(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::SeqCst);
    }

    /// The scratch table's extra columns, when the rules keep any.
    fn layout(&self) -> Option<Layout> {
        let p = &self.projection;
        (!self.rules.columns().is_empty() && p.columns.len() > p.nk).then(|| Layout {
            rules: self.rules.clone(),
            values: p.nk..p.columns.len(),
        })
    }

    fn progress(&self) -> Progress {
        let phase = match self.phase.load(Ordering::SeqCst) {
            0 if self.preparing.load(Ordering::SeqCst) > 0 => Phase::Preparing,
            0 | 1 => Phase::Reading,
            2 => Phase::Comparing,
            3 => Phase::LoadingDifferences,
            _ => Phase::LoadingEqual,
        };
        Progress {
            rows: [
                self.read[0].load(Ordering::Relaxed),
                self.read[1].load(Ordering::Relaxed),
            ],
            phase,
            differences: self.differences.load(Ordering::Relaxed),
        }
    }

    /// Past the limits (`share` 1) or half of them (`share` 2).
    fn over(&self, rows: usize, bytes: usize, share: usize) -> bool {
        rows > self.in_memory_rows / share || bytes > self.in_memory_bytes / share
    }

    /// The estimated bytes of a query's rows that may queue between a
    /// driver host's reader thread and the task that reads ([`Relay`]):
    /// held there, as much as the loader's queue; on the DuckDB host, which
    /// can't be held, twice what stays in memory before the compare stops.
    fn relay_cap(&self, hold: bool) -> usize {
        let twice = self.in_memory_bytes.saturating_mul(2);
        if hold {
            twice.min(QUEUE_BYTES as usize)
        } else {
            twice
        }
    }

    /// A query side's result said its compared columns' vector elements.
    fn said_columns(&self, side: usize, elements: Vec<Option<VectorElement>>) {
        *lock(&self.query_vectors[side]) = Some(elements);
        self.query_said.notify_waiters();
    }

    /// A query side's read is over: the other side stops waiting for its
    /// columns.
    fn query_ended(&self, side: usize) {
        self.query_over[side].store(true, Ordering::SeqCst);
        self.query_said.notify_waiters();
    }

    /// Whether `side` can decide how the query compare's vectors compare:
    /// the other side said its columns, or never will.
    fn other_said(&self, side: usize) -> bool {
        let other = 1 - side;
        lock(&self.query_vectors[other]).is_some() || self.query_over[other].load(Ordering::SeqCst)
    }

    /// How the query compare's columns compare their vectors: decided by the
    /// first side that asks, from both results' marks (a side that hasn't
    /// said its columns counts as having no vectors), and kept for both.
    fn query_precision(&self) -> &[Option<vectors::Precision>] {
        self.query_precision.get_or_init(|| {
            let of = |side: usize| lock(&self.query_vectors[side]).clone().unwrap_or_default();
            pair_precisions(&of(0), &of(1))
        })
    }

    /// Wait until the other side said its columns, its read is over, or the
    /// compare stopped.
    async fn wait_for_other_columns(&self, side: usize) {
        loop {
            let n = self.query_said.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if self.other_said(side) || self.ctl.is_stopped() {
                return;
            }
            tokio::select! {
                () = n => {}
                () = self.ctl.stopped() => return,
            }
        }
    }

    /// A batch of `side`'s projected rows (with their estimated sizes), from
    /// its sink.
    fn take(&self, side: usize, rows: Vec<(Vec<Value>, usize)>) -> std::io::Result<()> {
        let nk = self.projection.nk;
        let n = rows.len() as u64;
        let mut b = lock(&self.bufs[side]);
        for (row, size) in rows {
            let seq = b.seq;
            b.seq += 1;
            track_last(&mut b, &row, nk);
            if b.tx.is_none() {
                b.rows.push(row);
                b.bytes += size;
                continue;
            }
            let c = cells(side, seq, &row, nk, &*self.rules);
            b.batch_bytes += c.iter().map(Cell::size).sum::<usize>();
            b.batch.push(c);
            if b.batch.len() >= BATCH_ROWS || b.batch_bytes >= BATCH_BYTES {
                self.send_batch(&mut b)?;
            }
        }
        self.read[side].fetch_add(n, Ordering::Relaxed);
        let (held, bytes, spilling) = (b.rows.len(), b.bytes, b.tx.is_some());
        drop(b);
        if spilling {
            self.wait_while(|| {
                self.queued.load(Ordering::SeqCst) > QUEUE_BYTES
                    && !self.loader_gone.load(Ordering::SeqCst)
            });
        } else {
            self.held_in_memory(side, held, bytes);
        }
        Ok(())
    }

    /// Hand the batch being filled to the loader.
    fn send_batch(&self, b: &mut Buf) -> std::io::Result<()> {
        if b.batch.is_empty() {
            return Ok(());
        }
        let rows = std::mem::take(&mut b.batch);
        let bytes = std::mem::take(&mut b.batch_bytes);
        let Some(tx) = &b.tx else {
            return Ok(());
        };
        self.queued.fetch_add(bytes as u64, Ordering::SeqCst);
        tx.send(RowBatch { rows, bytes })
            .map_err(|_| std::io::Error::other("la base local dejó de recibir filas"))
    }

    /// `held` rows (`bytes`) of `side` are in memory: from half the limits
    /// the scratch DuckDB opens; past them the rows go to it, and the read
    /// waits until they can (memory holds no more than the limits).
    fn held_in_memory(&self, side: usize, held: usize, bytes: usize) {
        if self.over(held, bytes, 2) && !self.spill_soon.swap(true, Ordering::SeqCst) {
            self.wake.notify_waiters();
        }
        if !self.over(held, bytes, 1) {
            return;
        }
        if !self.spill_wanted.swap(true, Ordering::SeqCst) {
            self.wake.notify_waiters();
        }
        self.preparing.fetch_add(1, Ordering::SeqCst);
        self.wait_while(|| {
            let b = lock(&self.bufs[side]);
            !self.installed.load(Ordering::SeqCst) && self.over(b.rows.len(), b.bytes, 1)
        });
        self.preparing.fetch_sub(1, Ordering::SeqCst);
    }

    /// Hold the reading thread while `busy` (and nothing stopped). Where the
    /// runtime can't block (a current-thread runtime) it doesn't wait.
    fn wait_while(&self, busy: impl Fn() -> bool) {
        if !busy() || self.ctl.is_stopped() {
            return;
        }
        let handle = tokio::runtime::Handle::try_current();
        if matches!(&handle, Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread)
        {
            return;
        }
        let wait = || {
            while busy() && !self.ctl.is_stopped() {
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        if handle.is_ok() {
            tokio::task::block_in_place(wait);
        } else {
            wait();
        }
    }

    /// The scratch DuckDB is ready: what's in memory goes to it, and the
    /// rows read from now on go straight to `tx`.
    async fn install(&self, tx: mpsc::UnboundedSender<RowBatch>) -> CommandResult<()> {
        let nk = self.projection.nk;
        let mut taken: [Vec<Vec<Value>>; 2] = Default::default();
        {
            let _order = lock(&self.order);
            let done = self.reads_done.load(Ordering::SeqCst);
            for (side, t) in taken.iter_mut().enumerate() {
                let mut b = lock(&self.bufs[side]);
                *t = std::mem::take(&mut b.rows);
                b.bytes = 0;
                if !done {
                    b.tx = Some(tx.clone());
                }
            }
            self.installed.store(true, Ordering::SeqCst);
        }
        // Outside the buffers' locks: the reads go on meanwhile. Rows in
        // memory are the first ones read, numbered from 0. Batch by batch,
        // as the loader (polled alongside) takes them.
        let lost = || CommandError::Internal("la base local dejó de recibir filas".into());
        for (side, rows) in taken.into_iter().enumerate() {
            let mut batch = Buf {
                tx: Some(tx.clone()),
                ..Default::default()
            };
            for (n, row) in rows.into_iter().enumerate() {
                let c = cells(side, n as u64, &row, nk, &*self.rules);
                batch.batch_bytes += c.iter().map(Cell::size).sum::<usize>();
                batch.batch.push(c);
                if batch.batch.len() >= BATCH_ROWS || batch.batch_bytes >= BATCH_BYTES {
                    self.send_batch(&mut batch).map_err(|_| lost())?;
                    self.room().await?;
                }
            }
            self.send_batch(&mut batch).map_err(|_| lost())?;
        }
        Ok(())
    }

    /// Yield to the loader, and wait while it has more than enough to take.
    async fn room(&self) -> CommandResult<()> {
        tokio::task::yield_now().await;
        while self.queued.load(Ordering::SeqCst) > QUEUE_BYTES
            && !self.loader_gone.load(Ordering::SeqCst)
        {
            if self.ctl.is_stopped() {
                return Err(self.ctl.error());
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if self.ctl.is_stopped() {
            return Err(self.ctl.error());
        }
        Ok(())
    }

    /// Both reads ended (or one failed): the batches being filled go, and
    /// the loader's channel closes once nothing else holds it.
    fn finish_reads(&self) {
        let _order = lock(&self.order);
        self.reads_done.store(true, Ordering::SeqCst);
        for side in 0..2 {
            let mut b = lock(&self.bufs[side]);
            if b.tx.is_some() {
                if let Err(e) = self.send_batch(&mut b) {
                    tracing::debug!(%e, "data compare: last batch");
                }
                b.tx = None;
            }
        }
        self.wake.notify_waiters();
    }

    /// Wait until `ready` (or a stop).
    async fn wait_for(&self, ready: impl Fn() -> bool) {
        loop {
            let n = self.wake.notified();
            tokio::pin!(n);
            n.as_mut().enable();
            if ready() || self.ctl.is_stopped() {
                return;
            }
            tokio::select! {
                () = n => {}
                () = self.ctl.stopped() => return,
            }
        }
    }
}

/// Keep the greatest non-NULL key of a one-column key.
fn track_last(b: &mut Buf, row: &[Value], nk: usize) {
    if nk != 1 || row[0].is_null() {
        return;
    }
    let v = sort_value(&row[0]);
    let greater = b
        .last
        .as_ref()
        .is_none_or(|(l, _)| v.cmp_with(l, false) == std::cmp::Ordering::Greater);
    if greater {
        b.last = Some((v, row[0].clone()));
    }
}

/// A side's batches as its driver reads them: each row projected to the
/// compared columns (found by name, ignoring case, in the read's columns).
struct SideSink {
    side: usize,
    job: Arc<Job>,
    /// The read's position of each compared column, and whether an earlier
    /// compared column already took it (a key also asked as a column).
    pick: Option<Vec<(usize, Option<usize>)>>,
}

impl SideSink {
    fn refuse(&self, e: CommandError) -> std::io::Error {
        let io = std::io::Error::other(e.to_string());
        self.job.ctl.fail(e);
        io
    }
}

impl BatchSink for SideSink {
    fn begin(&mut self, columns: &[TransferColumn]) -> std::io::Result<()> {
        if self.pick.is_some() {
            return Ok(());
        }
        let p = &self.job.projection;
        let mut pick: Vec<(usize, Option<usize>)> = Vec::with_capacity(p.columns.len());
        for (i, name) in p.names(self.side).iter().enumerate() {
            let Some(at) = columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
            else {
                return Err(self.refuse(CommandError::BadRequest(if i < p.nk {
                    format!("la columna clave «{name}» no está en las dos tablas")
                } else {
                    format!("la lectura de la tabla no trae la columna «{name}»")
                })));
            };
            let earlier = pick.iter().position(|(x, _)| *x == at);
            pick.push((at, earlier));
        }
        self.pick = Some(pick);
        Ok(())
    }

    fn batch(&mut self, batch: RowBatch) -> std::io::Result<()> {
        if self.job.ctl.is_stopped() {
            return Err(std::io::Error::other("la comparación se detuvo"));
        }
        let Some(pick) = &self.pick else {
            return Err(self.refuse(CommandError::Internal(
                "la lectura dio filas sin decir sus columnas".into(),
            )));
        };
        let bools = &self.job.projection.bools[self.side];
        let precision = &self.job.projection.precision;
        let rows = batch
            .rows
            .into_iter()
            .map(|mut r| {
                let mut size = 0;
                let mut out: Vec<Value> = Vec::with_capacity(pick.len());
                for (i, &(at, earlier)) in pick.iter().enumerate() {
                    let v = match earlier {
                        Some(e) => out[e].clone(),
                        None => {
                            let c = r
                                .get_mut(at)
                                .map_or(Cell::Null, |c| std::mem::replace(c, Cell::Null));
                            size += c.size();
                            value_of(c)
                        }
                    };
                    out.push(if bools[i] {
                        as_bool(v)
                    } else {
                        vectors::compared(v, precision.get(i).copied().flatten())
                    });
                }
                (out, size)
            })
            .collect();
        self.job.take(self.side, rows)
    }
}

/// A side's columns: its catalog's, or (a catalog that lists none) those of
/// a one-row read. A query's are the ones given (its result's, which the
/// UI read before): a query isn't run twice to learn them.
async fn names_of(
    ctl: &Ctl,
    s: &mut dyn Session,
    read: Read<'_>,
    cols: &[ColumnInfo],
) -> CommandResult<Vec<String>> {
    if !cols.is_empty() {
        return Ok(cols.iter().map(|c| c.name.clone()).collect());
    }
    let obj = match read {
        Read::Table(obj) => obj,
        Read::Query(_) => {
            return Err(CommandError::BadRequest(
                "faltan las columnas del resultado de la consulta".into(),
            ))
        }
    };
    let sql = s.browse_query(obj, 1);
    let mut out = QueryOutcome::default();
    tokio::select! {
        r = s.execute(&sql, 1, &mut out) => r?,
        () = ctl.stopped() => return Err(ctl.error()),
    };
    if let Some(e) = out.error.take() {
        return Err(CommandError::Sql(e));
    }
    Ok(out
        .results
        .into_iter()
        .find(|r| !r.columns.is_empty())
        .map(|r| r.columns.into_iter().map(|c| c.name).collect())
        .unwrap_or_default())
}

/// Read a side whole into its sink.
async fn read_side(
    job: &Arc<Job>,
    side: usize,
    s: &mut dyn Session,
    read: Read<'_>,
    hold: bool,
) -> CommandResult<()> {
    let obj = match read {
        Read::Table(obj) => obj,
        Read::Query(sql) => return read_query(job, side, s, sql, hold).await,
    };
    let sink = Arc::new(Mutex::new(SideSink {
        side,
        job: job.clone(),
        pick: None,
    }));
    let spec = ReadSpec {
        table: obj.clone(),
        columns: Some(job.projection.names(side)),
        filter: None,
    };
    let r = tokio::select! {
        r = s.read_batches(&spec, sink) => r,
        () = job.ctl.stopped() => return Err(job.ctl.error()),
    };
    if job.ctl.is_stopped() {
        return Err(job.ctl.error());
    }
    r?;
    Ok(())
}

/// "la izquierda" / "la derecha", for what the user reads.
fn side_name(side: usize) -> &'static str {
    if side == 0 {
        "la izquierda"
    } else {
        "la derecha"
    }
}

/// A projected value's estimated size in memory (as [`Cell::size`]).
fn value_size(v: &Value) -> usize {
    16 + match v {
        Value::String(s) => s.len(),
        Value::Array(_) | Value::Object(_) => v.to_string().len(),
        _ => 0,
    }
}

/// A query's row sink: it projects each row to the compared columns and
/// hands them over in batches.
///
/// - An in-process driver calls it on the runtime (the task that reads, or
///   a blocking thread of it): the batch goes to the compare right there,
///   and waiting for room holds the driver back, as a table read's sink
///   does.
/// - A driver host calls it on its reader thread: the batch goes to the
///   task that reads ([`read_query`]), which waits for room. The host's
///   protocol has no window for a run's rows (as it has for
///   `ReadBatches`), so what queues meanwhile is bounded here
///   ([`Relay::cap`]): past it, the reader thread waits for the task to
///   take them, which holds the host back. Not on the DuckDB host
///   ([`Source::hold`] false): its reader thread also brings the scratch
///   DuckDB's replies, the very ones the task may be waiting for, so there
///   it never waits, and a result that runs that far ahead stops the
///   compare with a message instead of filling the memory.
struct Relay {
    side: usize,
    job: Arc<Job>,
    tx: mpsc::UnboundedSender<Vec<(Vec<Value>, usize)>>,
    /// Estimated bytes sent to the task that reads and not taken yet.
    queued: Arc<AtomicUsize>,
    /// Past this many queued bytes the reader thread waits, or (`hold`
    /// false) the compare stops.
    cap: usize,
    hold: bool,
    /// The result set compared (the first with columns), and where each
    /// compared column is in it (an earlier compared column's place when
    /// it's the same one).
    index: Option<usize>,
    pick: Vec<(usize, Option<usize>)>,
    bools: Vec<bool>,
    /// The rows read, their vectors not yet as compared: until the other
    /// side's result says its columns (or won't), how a column compares
    /// isn't known ([`Job::query_precision`]), so they wait here, up to
    /// [`Relay::cap`].
    batch: Vec<(Vec<Value>, usize)>,
    batch_bytes: usize,
}

impl Relay {
    fn refuse(&self, e: CommandError) -> std::io::Error {
        let io = std::io::Error::other(e.to_string());
        self.job.ctl.fail(e);
        io
    }

    /// The batch, its vector cells as compared: a column that holds dense
    /// vectors on either side ([`Job::query_precision`]), at the precision
    /// both sides use.
    fn take_batch(&mut self) -> Vec<(Vec<Value>, usize)> {
        let mut rows = std::mem::take(&mut self.batch);
        let precision = self.job.query_precision();
        if precision.iter().any(Option::is_some) {
            for (row, _) in &mut rows {
                for (i, v) in row.iter_mut().enumerate() {
                    if let Some(p) = precision.get(i).copied().flatten() {
                        if !self.bools.get(i).copied().unwrap_or(false) {
                            *v = vectors::compared(std::mem::take(v), Some(p));
                        }
                    }
                }
            }
        }
        rows
    }

    /// Hand the batch over: to the compare on the runtime, else (a host's
    /// reader thread) to the task that reads, within [`Relay::cap`]. Not
    /// before the other side's result said its columns (or won't): the
    /// rows wait here meanwhile, up to [`Relay::cap`], past which this
    /// side's own marks decide.
    fn send(&mut self) -> std::io::Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        if self.job.query_precision.get().is_none()
            && !self.job.other_said(self.side)
            && self.batch_bytes <= self.cap
        {
            return Ok(());
        }
        let bytes = std::mem::take(&mut self.batch_bytes);
        let rows = self.take_batch();
        if tokio::runtime::Handle::try_current().is_ok() {
            return self.job.take(self.side, rows);
        }
        let queued = self.queued.fetch_add(bytes, Ordering::SeqCst) + bytes;
        self.tx
            .send(rows)
            .map_err(|_| std::io::Error::other("la lectura terminó"))?;
        if queued <= self.cap {
            return Ok(());
        }
        if !self.hold {
            return Err(self.refuse(CommandError::State(format!(
                "la consulta de {} trae filas más rápido de lo que DBine las puede guardar para compararlas: acotala (menos filas o columnas) o compará la tabla o la vista",
                side_name(self.side)
            ))));
        }
        // Hold the reader thread (and so the host) until the task took
        // enough, the compare stopped or the read ended.
        while self.queued.load(Ordering::SeqCst) > self.cap {
            if self.job.ctl.is_stopped() {
                return Err(std::io::Error::other("la comparación se detuvo"));
            }
            if self.tx.is_closed() {
                return Err(std::io::Error::other("la lectura terminó"));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

/// A result's column that comes twice (ignoring case): which of the two
/// would be compared?
pub(crate) fn repeated_column(columns: &[ResultColumn]) -> Option<&str> {
    let mut seen = HashSet::with_capacity(columns.len());
    columns
        .iter()
        .find(|c| !seen.insert(c.name.to_lowercase()))
        .map(|c| c.name.as_str())
}

/// What the user reads about a result with a repeated column: of the
/// query being read (`side` `None`) or of one side's.
pub(crate) fn repeated_column_error(side: Option<usize>, name: &str) -> CommandError {
    let unnamed = name.trim().is_empty();
    CommandError::BadRequest(match side {
        None if unnamed => {
            "la consulta devuelve más de una columna sin nombre: poneles un alias".into()
        }
        None => format!("la consulta devuelve dos columnas «{name}»: poneles un alias"),
        Some(side) if unnamed => format!(
            "la consulta de {} devuelve más de una columna sin nombre: poneles un alias",
            side_name(side)
        ),
        Some(side) => format!(
            "la consulta de {} devuelve dos columnas «{name}»: poneles un alias",
            side_name(side)
        ),
    })
}

impl RowSink for Relay {
    fn begin(&mut self, index: usize, columns: &[ResultColumn]) -> std::io::Result<()> {
        if columns.is_empty() {
            return Ok(());
        }
        if self.index.is_some() {
            return Err(self.refuse(CommandError::BadRequest(format!(
                "la consulta de {} devuelve más de un resultado: dejá una sola consulta",
                side_name(self.side)
            ))));
        }
        if let Some(name) = repeated_column(columns) {
            return Err(self.refuse(repeated_column_error(Some(self.side), name)));
        }
        let find = |n: &str| {
            columns
                .iter()
                .position(|c| c.name == n)
                .or_else(|| columns.iter().position(|c| c.name.eq_ignore_ascii_case(n)))
        };
        let mut pick: Vec<(usize, Option<usize>)> = Vec::new();
        let mut bools = Vec::new();
        let mut vecs: Vec<Option<VectorElement>> = Vec::new();
        let catalog = &self.job.projection.vectors[self.side];
        for (i, name) in self.job.projection.names(self.side).into_iter().enumerate() {
            let Some(at) = find(&name) else {
                return Err(self.refuse(CommandError::BadRequest(format!(
                    "el resultado de {} no trae la columna «{name}»: volvé a leer sus columnas",
                    side_name(self.side)
                ))));
            };
            let earlier = pick.iter().position(|(x, _)| *x == at);
            pick.push((at, earlier));
            bools.push(is_bool_type(&columns[at].type_name));
            vecs.push(match &columns[at].vector {
                Some(m) if !m.sparse => Some(m.element),
                Some(_) => None,
                None => catalog.get(i).copied().flatten(),
            });
        }
        *lock(&self.job.query_columns[self.side]) = columns.to_vec();
        self.index = Some(index);
        self.pick = pick;
        self.bools = bools;
        self.job.said_columns(self.side, vecs);
        Ok(())
    }

    fn row(&mut self, index: usize, row: &[Value]) -> std::io::Result<()> {
        if self.job.ctl.is_stopped() {
            return Err(std::io::Error::other("la comparación se detuvo"));
        }
        if self.index != Some(index) {
            return Ok(());
        }
        let mut size = 0;
        let mut out: Vec<Value> = Vec::with_capacity(self.pick.len());
        for (i, &(at, earlier)) in self.pick.iter().enumerate() {
            let v = match earlier {
                Some(e) => out[e].clone(),
                None => {
                    let v = row.get(at).cloned().unwrap_or(Value::Null);
                    size += value_size(&v);
                    v
                }
            };
            // Vector cells are made as compared as the batch goes
            // ([`Relay::take_batch`]).
            out.push(if self.bools[i] { as_bool(v) } else { v });
        }
        self.batch.push((out, size));
        self.batch_bytes += size;
        if self.batch.len() >= BATCH_ROWS || self.batch_bytes >= BATCH_BYTES {
            self.send()?;
        }
        Ok(())
    }
}

/// Read a query's whole result: `execute` with no row limit, its rows
/// streamed to a [`Relay`] and taken here. Only its first result set with
/// columns is compared, and a second one is refused (which rows would be
/// compared?). A result the engine cut (an API's row cap, flagged by the
/// driver as `truncated`) is refused: a compare is whole or it isn't.
async fn read_query(
    job: &Arc<Job>,
    side: usize,
    s: &mut dyn Session,
    sql: &str,
    hold: bool,
) -> CommandResult<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicUsize::new(0));
    let relay = Arc::new(Mutex::new(Relay {
        side,
        job: job.clone(),
        tx,
        queued: queued.clone(),
        cap: job.relay_cap(hold),
        hold,
        index: None,
        pick: Vec::new(),
        bools: Vec::new(),
        batch: Vec::new(),
        batch_bytes: 0,
    }));
    // However this read ends, the other side stops waiting for its columns.
    struct Ended<'a>(&'a Job, usize);
    impl Drop for Ended<'_> {
        fn drop(&mut self) {
            self.0.query_ended(self.1);
        }
    }
    let _ended = Ended(job, side);
    let mut out = QueryOutcome {
        sink: Some(RowSinkRef(relay.clone())),
        ..Default::default()
    };
    // The first failure to take rows (the scratch DuckDB stopped taking
    // them); the compare stops with it.
    let mut fed: CommandResult<()> = Ok(());
    let give = |rows: Vec<(Vec<Value>, usize)>, fed: &mut CommandResult<()>| {
        if fed.is_ok() && !rows.is_empty() {
            if let Err(e) = job.take(side, rows) {
                let e = CommandError::Internal(e.to_string());
                job.ctl.fail(e.clone());
                *fed = Err(e);
            }
        }
    };
    // A batch the relay queued: taken (once the compare has room for it),
    // it leaves the relay's count, which lets a held reader thread go on.
    let unqueue = |rows: Vec<(Vec<Value>, usize)>, fed: &mut CommandResult<()>| {
        let bytes: usize = rows.iter().map(|r| r.1).sum();
        give(rows, fed);
        queued.fetch_sub(bytes, Ordering::SeqCst);
    };
    let ran = {
        let run = dbine_driver::whole_values(true, s.execute(sql, usize::MAX, &mut out));
        tokio::pin!(run);
        let mut open = true;
        loop {
            tokio::select! {
                biased;
                rows = rx.recv(), if open => match rows {
                    Some(rows) => unqueue(rows, &mut fed),
                    None => open = false,
                },
                r = &mut run => break Some(r),
                () = job.ctl.stopped() => break None,
            }
        }
    };
    out.sink = None;
    let Some(ran) = ran.filter(|_| !job.ctl.is_stopped()) else {
        return Err(job.ctl.error());
    };
    // What's still queued, then the batch the relay was filling: its vector
    // cells compare as the other side's, once that side said its columns
    // (or won't).
    while let Ok(rows) = rx.try_recv() {
        unqueue(rows, &mut fed);
    }
    job.query_ended(side);
    if !lock(&relay).batch.is_empty() {
        job.wait_for_other_columns(side).await;
        if job.ctl.is_stopped() {
            return Err(job.ctl.error());
        }
    }
    let rest = lock(&relay).take_batch();
    give(rest, &mut fed);
    let failed =
        |e: String| CommandError::Sql(format!("la consulta de {} falló: {e}", side_name(side)));
    ran.map_err(|e| failed(e.to_string()))?;
    if let Some(e) = out.error.take() {
        return Err(failed(e));
    }
    if job.ctl.is_stopped() {
        return Err(job.ctl.error());
    }
    if let Some(e) = out.sink_error.take() {
        return Err(CommandError::Internal(e));
    }
    fed?;
    if lock(&relay).index.is_none() {
        return Err(CommandError::BadRequest(format!(
            "la consulta de {} no devolvió un resultado con columnas",
            side_name(side)
        )));
    }
    if out.results.iter().any(|r| r.truncated) {
        return Err(CommandError::BadRequest(format!(
            "el motor cortó el resultado de {}: no se comparan resultados parciales",
            side_name(side)
        )));
    }
    // A driver that learns the types as the run ends (PostgreSQL's, which
    // streams rows before it says them) gives them with the results: the
    // result's screen shows them.
    let mut qc = lock(&job.query_columns[side]);
    if qc.iter().all(|c| c.type_name.is_empty()) {
        let same_names = |cols: &[ResultColumn]| {
            cols.len() == qc.len() && cols.iter().zip(qc.iter()).all(|(a, b)| a.name == b.name)
        };
        if let Some(r) = out.results.iter().find(|r| same_names(&r.columns)) {
            *qc = r.columns.clone();
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The scratch DuckDB

/// A compare's own encrypted DuckDB, in a folder of its own that goes when
/// it closes (or, if it's dropped without closing, right then).
struct Scratch {
    session: Option<Box<dyn Session>>,
    dir: PathBuf,
    /// The columns past [`COLUMNS`] (none: the hashes decide).
    layout: Option<Layout>,
}

/// What the user reads when a big table can't go to DuckDB.
fn too_big(why: &str) -> CommandError {
    CommandError::State(format!(
        "la tabla es demasiado grande para compararla en memoria y no se pudo abrir DuckDB, la base local donde DBine compara las tablas grandes: {why}"
    ))
}

impl Scratch {
    /// Open it in a new folder of `root`, on `driver` (the app's DuckDB when
    /// `None`), DuckDB taking at most `memory_limit` of memory and, when
    /// given, that many threads ([`resources`]).
    async fn open(
        root: Option<&Path>,
        ctl: &Ctl,
        driver: Option<&Arc<dyn Driver>>,
        memory_limit: &str,
        threads: Option<usize>,
    ) -> CommandResult<Scratch> {
        let root = root.ok_or_else(|| too_big("no hay una carpeta de datos de DBine"))?;
        let dir = root.join(uuid::Uuid::new_v4().simple().to_string());
        std::fs::create_dir_all(dir.join("tmp")).map_err(|e| too_big(&e.to_string()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [root, dir.as_path()] {
                let _ = std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700));
            }
        }
        let mut scratch = Scratch {
            session: None,
            dir: dir.clone(),
            layout: None,
        };
        // A key for this compare only, in memory only.
        let opened = async move {
            let key = local_duckdb::new_key().map_err(|e| e.to_string())?;
            let mut s = match driver {
                Some(d) => d.connect(&local_duckdb::config(), None).await,
                None => local_duckdb::open_session().await,
            }
            .map_err(|e| e.to_string())?;
            let set = async {
                local_duckdb::configure_with(s.as_mut(), &dir, &key, memory_limit).await?;
                if let Some(n) = threads {
                    local_duckdb::exec(s.as_mut(), &format!("SET threads = {n}"))
                        .await
                        .map_err(|e| {
                            local_duckdb::SetupError::Other(local_duckdb::redact(e, &key))
                        })?;
                }
                local_duckdb::attach(s.as_mut(), &dir, FILE, ALIAS, &key).await?;
                local_duckdb::lock(s.as_mut(), ALIAS, &key).await
            }
            .await;
            set.map_err(|e| local_duckdb::redact(e.reason(), &key))?;
            Ok::<_, String>(s)
        };
        let opened = tokio::select! {
            r = opened => r,
            () = ctl.stopped() => {
                scratch.close().await;
                return Err(ctl.error());
            }
        };
        match opened {
            Ok(s) => {
                if let Some(i) = s.interrupter() {
                    ctl.add_stopper(i);
                }
                scratch.session = Some(s);
                Ok(scratch)
            }
            Err(why) => {
                tracing::warn!(%why, "data compare: the scratch DuckDB didn't open");
                scratch.close().await;
                Err(too_big(&why))
            }
        }
    }

    fn session(&mut self) -> &mut dyn Session {
        self.session
            .as_deref_mut()
            .expect("an open scratch database")
    }

    /// Run `sql` unless the compare stops.
    async fn exec(&mut self, ctl: &Ctl, sql: &str) -> CommandResult<QueryOutcome> {
        let s = self.session();
        tokio::select! {
            r = local_duckdb::exec(s, sql) => r,
            () = ctl.stopped() => Err(ctl.error()),
        }
    }

    /// The scratch table's columns: [`COLUMNS`], then the layout's (which
    /// may be NULL).
    fn table_columns(&self) -> Vec<(String, &'static str, bool)> {
        let extra = self
            .layout
            .as_ref()
            .map(Layout::columns)
            .unwrap_or_default();
        COLUMNS
            .iter()
            .map(|(n, t)| (n.to_string(), *t, false))
            .chain(extra.into_iter().map(|(n, t)| (n, t, true)))
            .collect()
    }

    /// The layout's columns as a view selects them (`, c2, x2…`).
    fn extra_select(&self) -> String {
        self.layout
            .as_ref()
            .map(Layout::columns)
            .unwrap_or_default()
            .iter()
            .map(|(n, _)| format!(", {n}"))
            .collect()
    }

    /// Whether two rows of the same key are the same, over `l` and `r`.
    fn same_sql(&self) -> String {
        self.layout
            .as_ref()
            .map_or_else(|| HASHES_SAME.to_string(), Layout::same_sql)
    }

    /// Whether a row of `view` whose key the other side lacks counts as
    /// the same ([`Rules::lone_same`]).
    fn lone_same_sql(&self, view: &str) -> String {
        self.layout
            .as_ref()
            .map_or_else(|| "false".to_string(), |l| l.lone_same_sql(view))
    }

    async fn create(&mut self, ctl: &Ctl) -> CommandResult<()> {
        let defs: Vec<String> = self
            .table_columns()
            .iter()
            .map(|(n, t, _)| format!("{n} {t}"))
            .collect();
        self.exec(
            ctl,
            &format!("CREATE TABLE main.rows ({})", defs.join(", ")),
        )
        .await?;
        Ok(())
    }

    /// Load every batch until the channel closes.
    async fn load(&mut self, ctl: &Ctl, source: &mut Feed) -> CommandResult<u64> {
        let columns = self.table_columns();
        let spec = LoadSpec {
            table: ObjectRef {
                kind: "table".into(),
                schema: Some("main".into()),
                name: "rows".into(),
            },
            columns: columns.iter().map(|(n, _, _)| n.clone()).collect(),
            table_lock: false,
            keep_identity: false,
            commit_rows: LoadSpec::DEFAULT_COMMIT_ROWS,
            commit_bytes: LoadSpec::DEFAULT_COMMIT_BYTES,
        };
        let tcols: Vec<TransferColumn> = columns
            .iter()
            .map(|(n, t, nullable)| TransferColumn {
                name: n.clone(),
                type_name: t.to_string(),
                nullable: *nullable,
            })
            .collect();
        let s = self.session();
        tokio::select! {
            r = s.bulk_load(&spec, &tcols, source, &|_| {}) => Ok(r?),
            () = ctl.stopped() => Err(ctl.error()),
        }
    }

    /// Each side's rows and distinct keys, then the counts over the whole
    /// tables (the first row of a repeated key, by the order read).
    async fn counts(&mut self, ctl: &Ctl) -> CommandResult<(Counts, u64)> {
        let out = self
            .exec(
                ctl,
                "SELECT s, count(*), count(DISTINCT (k1, k2)) FROM main.rows GROUP BY s",
            )
            .await?;
        let mut per = [(0u64, 0u64); 2];
        for r in rows_of(&out) {
            if let (Some(s), Some(n), Some(d)) = (
                r.first().and_then(as_u64),
                r.get(1).and_then(as_u64),
                r.get(2).and_then(as_u64),
            ) {
                if let Some(slot) = per.get_mut(s as usize) {
                    *slot = (n, d);
                }
            }
        }
        // A repeated key counts once, as its first row read. The rows that
        // repeat one are found over narrow columns (side, order read, key's
        // hash) and each view leaves them out: a `QUALIFY row_number() … = 1`
        // over the view itself, DuckDB 2.0 turns into a grouping that keeps
        // every key's whole row (`v`, the layout's columns) in memory, which
        // ran out of 512 MB bringing back the differences over 4,000,000
        // rows of ~2.5 KB a side (the DBA's "failed to allocate data of
        // size 16.0 MiB").
        let repeated: Vec<String> = (0..2)
            .filter(|&s| per[s].0 > per[s].1)
            .map(|s| s.to_string())
            .collect();
        if !repeated.is_empty() {
            self.exec(
                ctl,
                &format!(
                    "CREATE TEMP TABLE dropped AS SELECT s, n FROM {ALIAS}.main.rows WHERE s IN ({}) \
                     QUALIFY row_number() OVER (PARTITION BY s, k1, k2 ORDER BY n) > 1",
                    repeated.join(", ")
                ),
            )
            .await?;
        }
        for (side, view) in ["l", "r"].into_iter().enumerate() {
            let first = if per[side].0 > per[side].1 {
                format!(" ANTI JOIN (SELECT n FROM dropped WHERE s = {side}) dropped USING (n)")
            } else {
                String::new()
            };
            let extra = self.extra_select();
            self.exec(
                ctl,
                &format!(
                    "CREATE TEMP VIEW {view} AS SELECT k1, k2, k, o, h1, h2, v{extra} FROM {ALIAS}.main.rows{first} WHERE s = {side}"
                ),
            )
            .await?;
        }
        // Never NULL: a pair is either the same or changed, and a row on
        // one side only is either the same (all blank, under NULL as BLANK)
        // or only there.
        let same = self.same_sql();
        let (lone_l, lone_r) = (self.lone_same_sql("l"), self.lone_same_sql("r"));
        let out = self
            .exec(
                ctl,
                &format!(
                    "SELECT \
                     count(*) FILTER (WHERE (l.k1 IS NOT NULL AND r.k1 IS NOT NULL AND {same}) \
                         OR (r.k1 IS NULL AND {lone_l}) OR (l.k1 IS NULL AND {lone_r})), \
                     count(*) FILTER (WHERE l.k1 IS NOT NULL AND r.k1 IS NOT NULL AND NOT {same}), \
                     count(*) FILTER (WHERE r.k1 IS NULL AND NOT {lone_l}), \
                     count(*) FILTER (WHERE l.k1 IS NULL AND NOT {lone_r}) \
                     FROM l FULL OUTER JOIN r ON {JOIN_ON}"
                ),
            )
            .await?;
        let row = local_duckdb::first_row(&out);
        let n = |i: usize| row.get(i).and_then(as_u64).unwrap_or(0);
        let counts = Counts {
            left: per[0].0,
            right: per[1].0,
            same: n(0),
            changed: n(1),
            only_left: n(2),
            only_right: n(3),
        };
        let dups = (per[0].0 - per[0].1) + (per[1].0 - per[1].1);
        Ok((counts, dups))
    }

    /// The first `max` differing rows in key order, back as projected rows
    /// in no particular order ([`finish`] orders and cuts them).
    ///
    /// No step sorts whole order keys: DuckDB's sort didn't fit long keys
    /// (a long text column) in the scratch memory (issue #107). With at most
    /// `max` differing rows they all come back; with more, [`Scratch::cut`]
    /// picks the first `max` by short windows of the order key.
    async fn differences(
        &mut self,
        ctl: &Ctl,
        job: &Arc<Job>,
        nk: usize,
        max: usize,
    ) -> CommandResult<Lists> {
        let same = self.same_sql();
        let (lone_l, lone_r) = (self.lone_same_sql("l"), self.lone_same_sql("r"));
        let differing = format!(
            "FROM l FULL OUTER JOIN r ON {JOIN_ON} \
             WHERE (r.k1 IS NULL AND NOT {lone_l}) OR (l.k1 IS NULL AND NOT {lone_r}) \
                 OR (l.k1 IS NOT NULL AND r.k1 IS NOT NULL AND NOT {same})"
        );
        // Which list and the key's hash: 20 bytes a row, whatever the key.
        self.exec(
            ctl,
            &format!(
                "CREATE TEMP TABLE d AS \
                 SELECT CASE WHEN r.k1 IS NULL THEN 0 WHEN l.k1 IS NULL THEN 1 ELSE 2 END AS kind, \
                 coalesce(l.k1, r.k1) AS k1, coalesce(l.k2, r.k2) AS k2 {differing}"
            ),
        )
        .await?;
        let out = self.exec(ctl, "SELECT count(*) FROM d").await?;
        let total = local_duckdb::first_value(&out)
            .and_then(as_u64)
            .unwrap_or(0);
        let rows = if total > max as u64 {
            // What the lists sort by ([`finish`]: the order key, then the
            // key; the left's, as the lists take it), in the encrypted file:
            // it can be long. Semi joins, so only `d`'s narrow rows are held
            // while each side streams by.
            self.exec(
                ctl,
                "CREATE TABLE main.g AS \
                 SELECT k1, k2, o || k AS o FROM l SEMI JOIN (SELECT k1, k2 FROM d WHERE kind <> 1) d USING (k1, k2) \
                 UNION ALL \
                 SELECT k1, k2, o || k AS o FROM r SEMI JOIN (SELECT k1, k2 FROM d WHERE kind = 1) d USING (k1, k2)",
            )
            .await?;
            self.cut(ctl, max as u64).await?;
            "(SELECT d.* FROM d JOIN pick ON pick.k1 = d.k1 AND pick.k2 = d.k2)"
        } else {
            "d"
        };
        self.rows_back(
            ctl,
            job,
            nk,
            &format!(
                "SELECT d.kind, l.v, r.v FROM {rows} d \
                 LEFT JOIN l ON l.k1 = d.k1 AND l.k2 = d.k2 \
                 LEFT JOIN r ON r.k1 = d.k1 AND r.k2 = d.k2"
            ),
        )
        .await
    }

    /// The first `max` equal rows in key order (issue #115), back as
    /// projected rows in no particular order ([`finish`] orders them): the
    /// left side's values, or the right's for a row only it has that counts
    /// as the same. Picked as [`Scratch::differences`] picks its rows, and
    /// after it: its `g` and `pick` go first.
    async fn equal(
        &mut self,
        ctl: &Ctl,
        job: &Arc<Job>,
        nk: usize,
        max: usize,
    ) -> CommandResult<Vec<Vec<Value>>> {
        let same = self.same_sql();
        let (lone_l, lone_r) = (self.lone_same_sql("l"), self.lone_same_sql("r"));
        for sql in ["DROP TABLE IF EXISTS main.g", "DROP TABLE IF EXISTS pick"] {
            self.exec(ctl, sql).await?;
        }
        self.exec(
            ctl,
            &format!(
                "CREATE TEMP TABLE e AS \
                 SELECT coalesce(l.k1, r.k1) AS k1, coalesce(l.k2, r.k2) AS k2 \
                 FROM l FULL OUTER JOIN r ON {JOIN_ON} \
                 WHERE (l.k1 IS NOT NULL AND r.k1 IS NOT NULL AND {same}) \
                     OR (r.k1 IS NULL AND {lone_l}) OR (l.k1 IS NULL AND {lone_r})"
            ),
        )
        .await?;
        let out = self.exec(ctl, "SELECT count(*) FROM e").await?;
        let total = local_duckdb::first_value(&out)
            .and_then(as_u64)
            .unwrap_or(0);
        let rows = if total > max as u64 {
            // What the list sorts by, as for the differences: the left's
            // order key and key; the right's for a row only it has.
            self.exec(
                ctl,
                "CREATE TABLE main.g AS \
                 SELECT k1, k2, o || k AS o FROM l SEMI JOIN e USING (k1, k2) \
                 UNION ALL \
                 SELECT k1, k2, o || k AS o FROM r \
                 SEMI JOIN (SELECT k1, k2 FROM e ANTI JOIN l USING (k1, k2)) e USING (k1, k2)",
            )
            .await?;
            self.cut(ctl, max as u64).await?;
            "(SELECT e.* FROM e JOIN pick ON pick.k1 = e.k1 AND pick.k2 = e.k2)"
        } else {
            "e"
        };
        let lists = self
            .rows_back(
                ctl,
                job,
                nk,
                &format!(
                    "SELECT 3, coalesce(l.v, r.v), NULL::VARCHAR FROM {rows} e \
                     LEFT JOIN l ON l.k1 = e.k1 AND l.k2 = e.k2 \
                     LEFT JOIN r ON r.k1 = e.k1 AND r.k2 = e.k2"
                ),
            )
            .await?;
        Ok(lists.equal)
    }

    /// The rows `sql` brings back (each its list's number, then the left's
    /// and the right's row as JSON text), into the lists.
    async fn rows_back(
        &mut self,
        ctl: &Ctl,
        job: &Arc<Job>,
        nk: usize,
        sql: &str,
    ) -> CommandResult<Lists> {
        let sink = Arc::new(Mutex::new(DiffSink {
            nk,
            job: job.clone(),
            lists: Lists::default(),
            error: None,
        }));
        let mut out = QueryOutcome {
            sink: Some(RowSinkRef(sink.clone())),
            ..Default::default()
        };
        let s = self.session();
        let r = tokio::select! {
            r = dbine_driver::whole_values(true, s.execute(sql, usize::MAX, &mut out)) => r,
            () = ctl.stopped() => return Err(ctl.error()),
        };
        out.sink = None;
        r?;
        if let Some(e) = out.sink_error.take().or(out.error.take()) {
            return Err(CommandError::Sql(e));
        }
        let mut sink = lock(&sink);
        if let Some(e) = sink.error.take() {
            return Err(CommandError::Internal(e));
        }
        Ok(std::mem::take(&mut sink.lists))
    }

    /// Of the differing rows (`main.g`: each one's order key followed by its
    /// key), the first `max` into `pick`, sorting [`CUT_WINDOW`] characters
    /// at a time: the rows whose window sorts before the `max`-th row's are
    /// in; the rows that tie it go on to the next window, until all that tie
    /// are needed. An order key always ends in its separator, so the order
    /// key then the key, concatenated, sort as [`finish`] sorts them (order
    /// key first, key on a tie), and character by character is the same as
    /// window by window. Keys that tie on their whole order key (text that
    /// differs only in case, numbers past `f64`'s precision) are cut by key,
    /// so at most `max` rows come back.
    async fn cut(&mut self, ctl: &Ctl, max: u64) -> CommandResult<()> {
        self.exec(ctl, "CREATE TEMP TABLE pick (k1 BIGINT, k2 BIGINT)")
            .await?;
        let mut need = max;
        let mut at = 1;
        while need > 0 {
            let w = format!("substr(g.o, {at}, {CUT_WINDOW})");
            // The window of the `need`-th row (`g` has at least `need`).
            self.exec(
                ctl,
                &format!(
                    "CREATE OR REPLACE TEMP TABLE t AS \
                     SELECT {w} AS w FROM g ORDER BY w LIMIT 1 OFFSET {}",
                    need - 1
                ),
            )
            .await?;
            let out = self
                .exec(
                    ctl,
                    &format!(
                        "SELECT count(*) FILTER (WHERE {w} < t.w), \
                         count(*) FILTER (WHERE {w} = t.w), any_value(t.w) = '' FROM g, t"
                    ),
                )
                .await?;
            let row = local_duckdb::first_row(&out);
            let (before, tied) = (
                row.first().and_then(as_u64).unwrap_or(0),
                row.get(1).and_then(as_u64).unwrap_or(0),
            );
            // Order key and key ended: those left are the same key.
            let ended = row.get(2).and_then(Value::as_bool).unwrap_or(true);
            let take = if tied <= need - before || ended {
                "<="
            } else {
                "<"
            };
            self.exec(
                ctl,
                &format!("INSERT INTO pick SELECT g.k1, g.k2 FROM g, t WHERE {w} {take} t.w"),
            )
            .await?;
            if take == "<=" || before + tied == 0 {
                break;
            }
            need -= before;
            self.exec(ctl, &format!("DELETE FROM g USING t WHERE {w} <> t.w"))
                .await?;
            at += CUT_WINDOW;
        }
        Ok(())
    }

    /// Close the session and delete the folder (database, WAL, temp files).
    async fn close(mut self) {
        drop(self.session.take());
        let dir = std::mem::take(&mut self.dir);
        if !local_duckdb::remove_dir(&dir).await {
            tracing::warn!(
                ?dir,
                "data compare: the scratch folder couldn't be deleted yet"
            );
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(self.session.take());
        if !self.dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// The loader's source: the batches the reads hand over.
struct Feed {
    rx: mpsc::UnboundedReceiver<RowBatch>,
    job: Arc<Job>,
}

#[dbine_driver::async_trait]
impl BatchSource for Feed {
    async fn next(&mut self) -> Option<RowBatch> {
        let b = self.rx.recv().await?;
        self.job.queued.fetch_sub(b.bytes as u64, Ordering::SeqCst);
        Some(b)
    }
}

/// The differing rows as they come back from DuckDB.
struct DiffSink {
    nk: usize,
    job: Arc<Job>,
    lists: Lists,
    error: Option<String>,
}

impl RowSink for DiffSink {
    fn begin(&mut self, _: usize, _: &[ResultColumn]) -> std::io::Result<()> {
        Ok(())
    }

    fn row(&mut self, _: usize, row: &[Value]) -> std::io::Result<()> {
        if self.job.ctl.is_stopped() {
            return Err(std::io::Error::other("la comparación se detuvo"));
        }
        let parse =
            |i: usize| -> Option<Vec<Value>> { serde_json::from_str(row.get(i)?.as_str()?).ok() };
        let kind = row.first().and_then(as_u64);
        let ok = match kind {
            Some(0) => parse(1).map(|p| self.lists.only_left.push(p)),
            Some(1) => parse(2).map(|p| self.lists.only_right.push(p)),
            Some(2) => parse(1).zip(parse(2)).map(|(l, r)| {
                let diff = differing(&*self.job.rules, &l, &r, self.nk);
                self.lists.changed.push(ChangedRow {
                    left: l,
                    right: r,
                    diff,
                });
            }),
            Some(3) => parse(1).map(|p| self.lists.equal.push(p)),
            _ => None,
        };
        if ok.is_none() && self.error.is_none() {
            self.error = Some("una fila no se pudo leer de la base local".into());
        }
        if kind != Some(3) {
            self.job.differences.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

fn rows_of(out: &QueryOutcome) -> &[Vec<Value>] {
    out.results
        .iter()
        .find(|r| !r.columns.is_empty())
        .map_or(&[], |r| &r.rows[..])
}

// ---------------------------------------------------------------------------
// Comparing

#[derive(Default)]
struct Lists {
    only_left: Vec<Vec<Value>>,
    only_right: Vec<Vec<Value>>,
    changed: Vec<ChangedRow>,
    equal: Vec<Vec<Value>>,
}

/// The comparison in memory (both sides small): by key, the first row read
/// of a repeated key compared. `keep_equal`: the equal rows are kept too
/// ([`finish`] cuts them).
fn in_memory(
    nk: usize,
    left: Vec<Vec<Value>>,
    right: Vec<Vec<Value>>,
    rules: &dyn Rules,
    keep_equal: bool,
) -> (Counts, Lists, u64) {
    let mut duplicate_keys = 0;
    let mut counts = Counts {
        left: left.len() as u64,
        right: right.len() as u64,
        ..Default::default()
    };
    let mut rmap: HashMap<String, Vec<Value>> = HashMap::with_capacity(right.len());
    for p in right {
        match rmap.entry(key_with(rules, &p, nk)) {
            std::collections::hash_map::Entry::Occupied(_) => duplicate_keys += 1,
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(p);
            }
        }
    }
    let mut lists = Lists::default();
    let mut seen = HashSet::with_capacity(left.len());
    for p in left {
        let k = key_with(rules, &p, nk);
        if !seen.insert(k.clone()) {
            duplicate_keys += 1;
            continue;
        }
        match rmap.remove(&k) {
            None if rules.lone_same(&p[nk..]) => {
                counts.same += 1;
                if keep_equal {
                    lists.equal.push(p);
                }
            }
            None => lists.only_left.push(p),
            Some(rp) => {
                let diff = differing(rules, &p, &rp, nk);
                if diff.is_empty() {
                    counts.same += 1;
                    if keep_equal {
                        lists.equal.push(p);
                    }
                } else {
                    lists.changed.push(ChangedRow {
                        left: p,
                        right: rp,
                        diff,
                    });
                }
            }
        }
    }
    for p in rmap.into_values() {
        if rules.lone_same(&p[nk..]) {
            counts.same += 1;
            if keep_equal {
                lists.equal.push(p);
            }
        } else {
            lists.only_right.push(p);
        }
    }
    counts.only_left = lists.only_left.len() as u64;
    counts.only_right = lists.only_right.len() as u64;
    counts.changed = lists.changed.len() as u64;
    (counts, lists, duplicate_keys)
}

/// Each list in key order and, past `max` rows in all, only the first
/// `max` of the three differences together in that order; of the equal
/// rows, the first `max_equal`.
fn finish(nk: usize, lists: Lists, max: usize, max_equal: usize, rules: &dyn Rules) -> Lists {
    type Keyed<T> = Vec<((String, String), T)>;
    fn keyed<T>(
        rows: Vec<T>,
        nk: usize,
        rules: &dyn Rules,
        row: impl Fn(&T) -> &[Value],
    ) -> Keyed<T> {
        let mut k: Keyed<T> = rows
            .into_iter()
            .map(|r| {
                let p = row(&r);
                ((order_key(&p[..nk]), key_with(rules, p, nk)), r)
            })
            .collect();
        k.sort_by(|a, b| a.0.cmp(&b.0));
        k
    }
    let mut ol = keyed(lists.only_left, nk, rules, |r| &r[..]);
    let mut or = keyed(lists.only_right, nk, rules, |r| &r[..]);
    let mut ch = keyed(lists.changed, nk, rules, |r| &r.left[..]);
    let mut eq = keyed(lists.equal, nk, rules, |r| &r[..]);
    eq.truncate(max_equal);
    if ol.len() + or.len() + ch.len() > max {
        let (mut i, mut j, mut c) = (0, 0, 0);
        for _ in 0..max {
            let a = ol.get(i).map(|x| &x.0);
            let b = or.get(j).map(|x| &x.0);
            let d = ch.get(c).map(|x| &x.0);
            let least = [a, b, d].into_iter().flatten().min();
            match least {
                Some(m) if Some(m) == a => i += 1,
                Some(m) if Some(m) == b => j += 1,
                Some(_) => c += 1,
                None => break,
            }
        }
        ol.truncate(i);
        or.truncate(j);
        ch.truncate(c);
    }
    let strip = |k: Keyed<Vec<Value>>| k.into_iter().map(|(_, r)| r).collect();
    Lists {
        only_left: strip(ol),
        only_right: strip(or),
        changed: ch.into_iter().map(|(_, r)| r).collect(),
        equal: strip(eq),
    }
}

/// Compare two tables whole. `progress` gets the rows read, the phase and
/// the differences brought back, about four times a second while it changes.
pub(crate) async fn compare(
    left: Side<'_>,
    right: Side<'_>,
    input: Input,
    opts: &Options,
    ctl: &Arc<Ctl>,
    progress: &(dyn Fn(&Progress) + Send + Sync),
) -> CommandResult<Compared> {
    compare_with(
        left.into(),
        right.into(),
        input,
        How::default(),
        opts,
        ctl,
        progress,
    )
    .await
}

/// [`compare`] for any two sources (tables or queries), with the columns
/// paired and the values compared as `how` says.
pub(crate) async fn compare_with(
    left: Source<'_>,
    right: Source<'_>,
    input: Input,
    how: How,
    opts: &Options,
    ctl: &Arc<Ctl>,
    progress: &(dyn Fn(&Progress) + Send + Sync),
) -> CommandResult<Compared> {
    // The compared columns, before reading: each side then projects its
    // rows as they come, whatever the other side is doing.
    let names = async {
        tokio::try_join!(
            names_of(ctl, left.session, left.read, &input.cols[0]),
            names_of(ctl, right.session, right.read, &input.cols[1])
        )
    };
    let (lnames, rnames) = names.await?;
    let projection = Arc::new(match &how.pairs {
        None => Projection::new(&input, &lnames, &rnames)?,
        Some(pairs) => Projection::paired(&input, pairs, &lnames, &rnames)?,
    });
    let mut job = Job::new(ctl.clone(), projection, opts);
    job.rules = how.rules;
    let job = Arc::new(job);
    let mut scratch: Option<Scratch> = None;
    let ticker = async {
        let mut last: Option<Progress> = None;
        loop {
            let p = job.progress();
            if last.as_ref() != Some(&p) {
                progress(&p);
                last = Some(p);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    let work = run(&job, left, right, opts, &mut scratch);
    let r = tokio::select! {
        r = work => r,
        _ = ticker => unreachable!("the ticker never ends"),
    };
    progress(&job.progress());
    if let Some(s) = scratch.take() {
        s.close().await;
    }
    r
}

async fn run(
    job: &Arc<Job>,
    left: Source<'_>,
    right: Source<'_>,
    opts: &Options,
    scratch: &mut Option<Scratch>,
) -> CommandResult<Compared> {
    let ctl = &job.ctl;
    let reads = async {
        let r = tokio::try_join!(
            read_side(job, 0, left.session, left.read, left.hold),
            read_side(job, 1, right.session, right.read, right.hold)
        );
        if let Err(e) = &r {
            ctl.fail(e.clone());
        }
        job.finish_reads();
        r.map(|_| ())
    };
    // A task of its own: a read waiting for room (its sink holds the reading
    // thread) must not hold up the loader that makes that room.
    let spilling = tokio::spawn(spill(
        job.clone(),
        opts.scratch.clone(),
        opts.duckdb.clone(),
    ));
    let (read, spilled) = tokio::join!(reads, spilling);
    let (opened, spilled) =
        spilled.unwrap_or_else(|e| (None, Err(CommandError::Internal(e.to_string()))));
    *scratch = opened;
    if ctl.is_stopped() {
        return Err(ctl.error());
    }
    read?;
    let spilled = spilled?;
    let projection = job.projection.clone();
    let nk = projection.nk;
    job.set_phase(Phase::Comparing);
    let (counts, lists, duplicate_keys) = match scratch.as_mut().filter(|_| spilled) {
        Some(s) => {
            let (counts, dups) = s.counts(ctl).await?;
            let read = job.progress().rows;
            if [counts.left, counts.right] != read {
                return Err(CommandError::Internal(format!(
                    "la base local recibió {}/{} filas de {}/{} leídas",
                    counts.left, counts.right, read[0], read[1]
                )));
            }
            job.set_phase(Phase::LoadingDifferences);
            let mut lists = s.differences(ctl, job, nk, opts.max_diff_rows).await?;
            if opts.max_equal_rows > 0 && counts.same > 0 {
                job.set_phase(Phase::LoadingEqual);
                lists.equal = s.equal(ctl, job, nk, opts.max_equal_rows).await?;
            }
            (counts, lists, dups)
        }
        None => {
            let take = |side: usize| std::mem::take(&mut lock(&job.bufs[side]).rows);
            let (l, r) = (take(0), take(1));
            in_memory(nk, l, r, &*job.rules, opts.max_equal_rows > 0)
        }
    };
    let total = counts.only_left + counts.only_right + counts.changed;
    let lists = finish(
        nk,
        lists,
        opts.max_diff_rows,
        opts.max_equal_rows,
        &*job.rules,
    );
    let last = |side: usize| lock(&job.bufs[side]).last.as_ref().map(|(_, v)| v.clone());
    let query_columns = |side: usize| std::mem::take(&mut *lock(&job.query_columns[side]));
    Ok(Compared {
        query_columns: [query_columns(0), query_columns(1)],
        last_keys: (nk == 1).then(|| (last(0), last(1))),
        counts,
        only_left: lists.only_left,
        only_right: lists.only_right,
        changed: lists.changed,
        equal: lists.equal,
        duplicate_keys,
        diff_truncated: total > opts.max_diff_rows as u64,
        spilled,
        projection,
    })
}

/// From half the limits: open the scratch DuckDB; past them: hand it what's
/// in memory, then load the rest as it's read. `false`: it stayed in memory
/// (a scratch database that didn't open then doesn't matter). The scratch
/// database comes back whatever happened, for the caller to close.
async fn spill(
    job: Arc<Job>,
    root: Option<PathBuf>,
    duckdb: Option<Arc<dyn Driver>>,
) -> (Option<Scratch>, CommandResult<bool>) {
    let ctl = &job.ctl;
    let flag = |f: &AtomicBool| f.load(Ordering::SeqCst);
    job.wait_for(|| flag(&job.spill_soon) || flag(&job.spill_wanted) || flag(&job.reads_done))
        .await;
    if ctl.is_stopped() || !(flag(&job.spill_soon) || flag(&job.spill_wanted)) {
        return (None, Ok(false));
    }
    // Reads that end in memory while it opens (DuckDB downloading on first
    // use…) don't wait for it: it's dropped, folder and all.
    let (memory, threads) = resources(job.layout().as_ref());
    let open = Scratch::open(root.as_deref(), ctl, duckdb.as_ref(), &memory, threads);
    let in_memory = job.wait_for(|| flag(&job.reads_done) && !flag(&job.spill_wanted));
    let opened = tokio::select! {
        r = open => r,
        () = in_memory => return (None, Ok(false)),
    };
    job.wait_for(|| flag(&job.spill_wanted) || flag(&job.reads_done))
        .await;
    if ctl.is_stopped() {
        return (opened.ok(), Err(ctl.error()));
    }
    if !flag(&job.spill_wanted) {
        return (opened.ok(), Ok(false));
    }
    let mut scratch = match opened {
        Ok(s) => s,
        Err(e) => {
            ctl.fail(e.clone());
            job.loader_gone.store(true, Ordering::SeqCst);
            return (None, Err(e));
        }
    };
    scratch.layout = job.layout();
    let r = async {
        scratch.create(ctl).await?;
        let (tx, rx) = mpsc::unbounded_channel();
        let mut feed = Feed {
            rx,
            job: job.clone(),
        };
        // What was in memory goes while the load runs.
        let install = async {
            let r = job.install(tx).await;
            if let Err(e) = &r {
                ctl.fail(e.clone());
            }
            r
        };
        let (installed, loaded) = tokio::join!(install, scratch.load(ctl, &mut feed));
        let loaded = installed.and(loaded.map(|_| ()));
        job.loader_gone.store(true, Ordering::SeqCst);
        drop(feed);
        loaded
    }
    .await;
    match r {
        Ok(()) => (Some(scratch), Ok(true)),
        Err(e) => {
            ctl.fail(e.clone());
            job.loader_gone.store(true, Ordering::SeqCst);
            (Some(scratch), Err(e))
        }
    }
}

#[cfg(test)]
#[path = "data_compare_whole_tests.rs"]
mod tests;
