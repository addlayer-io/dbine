//! The rows of an `execute_query` run on their way to the webview: once, in
//! order, in batches through the run's `rows` channel.
//!
//! An event's payload is evaluated by the webview as a script literal: the
//! rows of a big statement there cost seconds of main-thread time, and past
//! ~600k rows the literal itself throws (`RangeError`). The `query-progress`
//! event therefore carries each statement's metadata only ([`meta`]); its
//! rows go through a `tauri::ipc::Channel`, whose messages above 8 KiB the
//! webview fetches and parses as JSON, never as a script. The final response
//! then carries no rows at all: the UI puts each result's rows back from the
//! batches (`web/src/api/resultRows.ts`) before the call resolves.

use dbine_driver::{QueryOutcome, StatementResult};
use std::sync::Mutex;

/// JSON bytes per message: small enough that parsing one never holds the
/// webview's main thread for long (a few ms), big enough that the per-message
/// cost (a fetch round trip) doesn't add up.
pub const BATCH_BYTES: usize = 256 * 1024;
/// Rows per message at most, for narrow results.
pub const BATCH_ROWS: usize = 4_096;

/// Where a run's rows go, and what went there.
pub struct RowStream {
    send: Box<dyn Fn(String) + Send + Sync>,
    sent: Mutex<Sent>,
}

#[derive(Default)]
struct Sent {
    /// Messages sent: the response says how many to wait for.
    messages: u32,
    /// What each result index got.
    results: Vec<Option<Mark>>,
}

/// What a result's rows were when they were sent: a result whose rows
/// changed (or a report that didn't line up) is sent again at the end.
#[derive(PartialEq, Eq, Debug)]
struct Mark {
    rows: usize,
    first: Option<String>,
    last: Option<String>,
}

impl Mark {
    fn of(r: &StatementResult) -> Self {
        let json = |row: Option<&Vec<serde_json::Value>>| {
            row.map(|v| serde_json::to_string(v).unwrap_or_default())
        };
        Mark {
            rows: r.rows.len(),
            first: json(r.rows.first()),
            last: json(r.rows.last()),
        }
    }
}

/// One channel message: `{"result":i,"rows":[…]}`, with `"reset":true`
/// when the result's earlier rows must go.
fn messages(
    index: usize,
    rows: &[Vec<serde_json::Value>],
    reset: bool,
    mut emit: impl FnMut(String),
) {
    use std::io::Write;
    let mut rows = rows.iter().peekable();
    let mut reset = reset;
    loop {
        let mut buf: Vec<u8> = Vec::with_capacity(BATCH_BYTES + 4 * 1024);
        let _ = write!(buf, "{{\"result\":{index},");
        if reset {
            buf.extend_from_slice(b"\"reset\":true,");
        }
        buf.extend_from_slice(b"\"rows\":[");
        let mut n = 0;
        for row in rows.by_ref() {
            if n > 0 {
                buf.push(b',');
            }
            if serde_json::to_writer(&mut buf, row).is_err() {
                buf.extend_from_slice(b"[]");
            }
            n += 1;
            if buf.len() >= BATCH_BYTES || n >= BATCH_ROWS {
                break;
            }
        }
        buf.extend_from_slice(b"]}");
        // serde_json writes UTF-8 only.
        emit(String::from_utf8(buf).unwrap_or_default());
        reset = false;
        if rows.peek().is_none() {
            break;
        }
    }
}

impl RowStream {
    /// Batches go to `send`, each a JSON object, in order.
    pub fn new(send: impl Fn(String) + Send + Sync + 'static) -> Self {
        RowStream {
            send: Box::new(send),
            sent: Mutex::new(Sent::default()),
        }
    }

    fn write(&self, sent: &mut Sent, index: usize, r: &StatementResult) {
        if sent.results.len() <= index {
            sent.results.resize_with(index + 1, || None);
        }
        let reset = sent.results[index].is_some();
        sent.results[index] = Some(Mark::of(r));
        if r.rows.is_empty() && !reset {
            return;
        }
        let mut count = 0u32;
        messages(index, &r.rows, reset, |m| {
            count += 1;
            (self.send)(m);
        });
        sent.messages += count;
    }

    /// Results of a statement that just ended, the first one at `first` in
    /// the run's outcome.
    pub fn send(&self, first: usize, results: &[StatementResult]) {
        let mut sent = self.sent.lock().unwrap_or_else(|p| p.into_inner());
        for (k, r) in results.iter().enumerate() {
            self.write(&mut sent, first + k, r);
        }
    }

    /// The run ended with `out`: the rows of every result not sent yet (or
    /// not as it ended) go now. Returns how many messages the run sent.
    pub fn finish(&self, out: &QueryOutcome) -> u32 {
        let mut sent = self.sent.lock().unwrap_or_else(|p| p.into_inner());
        for (i, r) in out.results.iter().enumerate() {
            let same = sent
                .results
                .get(i)
                .and_then(Option::as_ref)
                .is_some_and(|m| *m == Mark::of(r));
            if !same {
                self.write(&mut sent, i, r);
            }
        }
        sent.messages
    }
}

/// A result as the `query-progress` event shows it: everything but its rows
/// (and their keys), which travel through the channel.
pub fn meta(r: &StatementResult) -> StatementResult {
    StatementResult {
        columns: r.columns.clone(),
        rows: Vec::new(),
        total_rows: r.total_rows,
        truncated: r.truncated,
        rows_affected: r.rows_affected,
        statement: r.statement,
        offset: r.offset,
        line: r.line,
        tag: r.tag.clone(),
        elapsed_ms: r.elapsed_ms,
        row_keys: None,
        total_exact: r.total_exact,
    }
}

/// Take every result's rows out of `out` (they went through the channel).
pub fn take_rows(out: &mut QueryOutcome) -> Vec<Vec<Vec<serde_json::Value>>> {
    out.results
        .iter_mut()
        .map(|r| std::mem::take(&mut r.rows))
        .collect()
}

/// Put back what [`take_rows`] took.
pub fn put_rows(out: &mut QueryOutcome, rows: Vec<Vec<Vec<serde_json::Value>>>) {
    for (r, rows) in out.results.iter_mut().zip(rows) {
        r.rows = rows;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ResultColumn;
    use serde_json::{json, Value};
    use std::sync::Arc;

    fn result(cols: usize, rows: usize, base: i64) -> StatementResult {
        StatementResult {
            columns: (0..cols)
                .map(|c| ResultColumn {
                    name: format!("c{c}"),
                    ..Default::default()
                })
                .collect(),
            rows: (0..rows)
                .map(|r| {
                    (0..cols)
                        .map(|c| json!(base + (r * cols + c) as i64))
                        .collect()
                })
                .collect(),
            total_rows: rows as u64,
            ..Default::default()
        }
    }

    /// Each message's length and its JSON.
    type Kept = Arc<Mutex<Vec<(usize, Value)>>>;

    /// A stream whose messages are kept, parsed.
    fn recorder() -> (RowStream, Kept) {
        let got = Arc::new(Mutex::new(Vec::new()));
        let keep = got.clone();
        let stream = RowStream::new(move |m: String| {
            let len = m.len();
            keep.lock()
                .unwrap()
                .push((len, serde_json::from_str(&m).unwrap()));
        });
        (stream, got)
    }

    /// The rows each result index got, in arrival order, as the UI assembles them.
    fn assemble(got: &[(usize, Value)]) -> Vec<Vec<Value>> {
        let mut parts: Vec<Vec<Value>> = Vec::new();
        for (_, m) in got {
            let i = m["result"].as_u64().unwrap() as usize;
            if parts.len() <= i {
                parts.resize_with(i + 1, Vec::new);
            }
            if m["reset"] == json!(true) {
                parts[i].clear();
            }
            parts[i].extend(m["rows"].as_array().unwrap().iter().cloned());
        }
        parts
    }

    fn outcome(results: Vec<StatementResult>) -> QueryOutcome {
        QueryOutcome {
            results,
            ..Default::default()
        }
    }

    fn rows_json(r: &StatementResult) -> Vec<Value> {
        r.rows.iter().map(|row| Value::Array(row.clone())).collect()
    }

    #[test]
    fn rows_go_once_in_order_and_in_batches() {
        let (stream, got) = recorder();
        let out = outcome(vec![
            result(20, 3_000, 0),
            result(1, 10, 1_000_000),
            result(2, 0, 0),
        ]);
        // Statement 1 ended: its result is reported live.
        stream.send(0, &out.results[..1]);
        // Statement 2 (two results) ended.
        stream.send(1, &out.results[1..]);
        let live = got.lock().unwrap().len();
        // The end sends nothing again: everything went already.
        let total = stream.finish(&out);
        assert_eq!(total as usize, live);
        let got = got.lock().unwrap();
        let parts = assemble(&got);
        assert_eq!(parts[0], rows_json(&out.results[0]));
        assert_eq!(parts[1], rows_json(&out.results[1]));
        // An empty result sends no message.
        assert!(parts.get(2).is_none_or(Vec::is_empty));
        // 3,000 rows x 20 columns: more than one batch, each within budget.
        let first: Vec<_> = got
            .iter()
            .filter(|(_, m)| m["result"] == json!(0))
            .collect();
        assert!(first.len() > 1, "{} messages", first.len());
        for (len, m) in &first {
            assert!(*len < BATCH_BYTES + 2_048, "{len} bytes");
            assert!(m["rows"].as_array().unwrap().len() <= BATCH_ROWS);
        }
    }

    #[test]
    fn what_never_went_live_goes_at_the_end() {
        let (stream, got) = recorder();
        let out = outcome(vec![result(3, 5, 0), result(3, 7, 100)]);
        assert_eq!(stream.finish(&out), 2);
        let parts = assemble(&got.lock().unwrap());
        assert_eq!(parts[0], rows_json(&out.results[0]));
        assert_eq!(parts[1], rows_json(&out.results[1]));
    }

    #[test]
    fn a_result_that_changed_after_its_report_is_sent_again() {
        let (stream, got) = recorder();
        let mut out = outcome(vec![result(2, 4, 0)]);
        stream.send(0, &out.results);
        // A report that didn't line up with the outcome (another result at
        // that index): the end replaces it.
        out.results[0] = result(2, 4, 500);
        stream.finish(&out);
        let got = got.lock().unwrap();
        assert_eq!(got.last().unwrap().1["reset"], json!(true));
        assert_eq!(assemble(&got)[0], rows_json(&out.results[0]));
    }

    #[test]
    fn the_progress_payload_has_no_rows() {
        let r = result(20, 5_000, 0);
        let m = meta(&r);
        assert!(m.rows.is_empty());
        assert_eq!(m.total_rows, 5_000);
        assert_eq!(m.columns.len(), 20);
        assert!(serde_json::to_string(&m).unwrap().len() < 2_048);
    }

    /// ~700k single-column rows: one array literal of that many rows threw
    /// `RangeError` in the webview. They now go as many bounded messages
    /// that cover every row once, in order.
    #[test]
    fn seven_hundred_thousand_rows_never_form_one_payload() {
        const N: usize = 700_000;
        let (stream, got) = recorder();
        let out = outcome(vec![result(1, N, 0)]);
        stream.send(0, &out.results);
        let total = stream.finish(&out);
        let got = got.lock().unwrap();
        assert_eq!(total as usize, got.len());
        assert!(got.len() >= N / BATCH_ROWS);
        let mut next = 0i64;
        for (len, m) in got.iter() {
            assert!(*len <= BATCH_BYTES + 1_024, "{len} bytes");
            let rows = m["rows"].as_array().unwrap();
            assert!(rows.len() <= BATCH_ROWS);
            for row in rows {
                assert_eq!(row, &json!([next]));
                next += 1;
            }
        }
        assert_eq!(next as usize, N);
    }

    #[test]
    fn rows_come_out_and_back() {
        let mut out = outcome(vec![result(2, 3, 0), result(1, 2, 9)]);
        let before = rows_json(&out.results[0]);
        let rows = take_rows(&mut out);
        assert!(out.results.iter().all(|r| r.rows.is_empty()));
        put_rows(&mut out, rows);
        assert_eq!(rows_json(&out.results[0]), before);
        assert_eq!(out.results[1].rows.len(), 2);
    }
}
