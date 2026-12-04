//! "Buscar en la base" › Datos on Redis, Valkey, Dragonfly and the other
//! servers of this driver (docs/search.md): the keys the key pattern finds
//! (as the key search reads it) are walked with `SCAN`, and the values of
//! strings and hashes are checked in DBine. Other types' values are never
//! read. The walk stops at the search's hits, at [`SCAN_KEYS`] keys (every
//! key `SCAN` returns counts, whatever its type) or at its time limit, and
//! answers what it found. A hash is read up to [`HASH_FIELDS`] fields.

use crate::{err, RedisSession};
use dbine_driver::keys::{glob_escape, has_wildcards};
use dbine_driver::value_search::{
    snippet, value_matches, ValueHit, ValueKind, ValueSearch, ValueSearchReport, SCAN_KEYS,
};
use dbine_driver::{kinds, ObjectRef, Result};
use redis::Value;
use std::collections::HashSet;
use std::time::Instant;

/// Keys a `SCAN` step asks for.
const SCAN_COUNT: &str = "1000";
/// Strings read by one `MGET`.
const MGET_BATCH: usize = 500;
/// Fields a hash's `HSCAN` step asks for.
const HSCAN_COUNT: &str = "1000";
/// Fields read at most from one hash; past them the search is marked as
/// stopped early (`truncated`).
const HASH_FIELDS: usize = 10_000;
/// The types whose values are read.
const SEARCHED: [&str; 2] = ["string", "hash"];

/// The `SCAN … MATCH` pattern of the key search's text: plain text finds
/// the keys that contain it, wildcards go as typed, nothing is every key.
pub(crate) fn scan_pattern(text: &str) -> String {
    let t = text.trim();
    if t.is_empty() {
        "*".into()
    } else if has_wildcards(t) {
        t.to_string()
    } else {
        format!("*{}*", glob_escape(t))
    }
}

fn key_ref(key: &[u8]) -> ObjectRef {
    ObjectRef {
        kind: kinds::KEY.into(),
        schema: None,
        name: String::from_utf8_lossy(key).into_owned(),
    }
}

/// A hit on one value of `key` (`column`: "" for a string's whole value,
/// the field for a hash's); `None` when it isn't text (UTF-8) or doesn't
/// hold the value.
fn value_hit(key: &[u8], column: &[u8], value: &[u8], search: &ValueSearch) -> Option<ValueHit> {
    let text = std::str::from_utf8(value).ok()?;
    if !value_matches(
        &serde_json::Value::String(text.into()),
        ValueKind::Text,
        search,
    ) {
        return None;
    }
    let (shown, whole) = snippet(text, &search.value);
    Some(ValueHit {
        table: Some(key_ref(key)),
        column: String::from_utf8_lossy(column).into_owned(),
        kind: ValueKind::Text,
        value: shown,
        whole,
        key: Vec::new(),
    })
}

/// The hits among a hash's fields.
pub(crate) fn field_hits(
    key: &str,
    fields: &[(Vec<u8>, Vec<u8>)],
    search: &ValueSearch,
) -> Vec<ValueHit> {
    fields
        .iter()
        .filter_map(|(f, v)| value_hit(key.as_bytes(), f, v, search))
        .collect()
}

fn bytes(v: &Value) -> Option<&[u8]> {
    match v {
        Value::BulkString(b) => Some(b),
        Value::SimpleString(s) => Some(s.as_bytes()),
        Value::VerbatimString { text, .. } => Some(text.as_bytes()),
        _ => None,
    }
}

fn text(v: &Value) -> String {
    bytes(v)
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default()
}

/// `[cursor, [items…]]`, a `SCAN`/`HSCAN` step's reply.
fn step(reply: Value) -> Option<(String, Vec<Vec<u8>>)> {
    let Value::Array(mut parts) = reply else {
        return None;
    };
    if parts.len() != 2 {
        return None;
    }
    let items = match parts.pop()? {
        Value::Array(items) => items
            .iter()
            .filter_map(|i| bytes(i).map(<[u8]>::to_vec))
            .collect(),
        // RESP3 servers may answer HSCAN's pairs as a map.
        Value::Map(pairs) => pairs
            .iter()
            .flat_map(|(k, v)| [bytes(k), bytes(v)])
            .flatten()
            .map(<[u8]>::to_vec)
            .collect(),
        _ => Vec::new(),
    };
    Some((text(&parts[0]), items))
}

/// Where the walk is: the hits, the keys `SCAN` returned (`scanned`), and
/// why it stopped.
struct Walk<'a> {
    search: &'a ValueSearch,
    limit: usize,
    deadline: Instant,
    report: ValueSearchReport,
    seen: HashSet<Vec<u8>>,
}

impl<'a> Walk<'a> {
    fn new(search: &'a ValueSearch) -> Self {
        Walk {
            search,
            limit: search.row_limit() as usize,
            deadline: Instant::now() + search.time_limit(),
            report: ValueSearchReport::default(),
            seen: HashSet::new(),
        }
    }

    /// Whether it must stop now, marking why.
    fn stop(&mut self) -> bool {
        if self.report.hits.len() >= self.limit || self.report.scanned >= SCAN_KEYS {
            self.report.truncated = true;
            return true;
        }
        if Instant::now() >= self.deadline {
            self.report.timed_out = true;
            return true;
        }
        false
    }

    /// The keys of a `SCAN` step not seen before, up to [`SCAN_KEYS`] in
    /// the whole walk, counted in `scanned` whatever their type.
    fn take(&mut self, keys: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        let room = SCAN_KEYS.saturating_sub(self.report.scanned) as usize;
        let mut taken = Vec::new();
        for k in keys {
            if taken.len() >= room {
                break;
            }
            if self.seen.insert(k.clone()) {
                taken.push(k);
            }
        }
        self.report.scanned += taken.len() as u64;
        taken
    }

    /// Cuts `fields` so a hash gives at most [`HASH_FIELDS`] (`read` so far);
    /// true when the hash was cut there (the search is marked `truncated`).
    fn cut_fields(&mut self, fields: &mut Vec<(Vec<u8>, Vec<u8>)>, read: &mut usize) -> bool {
        fields.truncate(HASH_FIELDS.saturating_sub(*read));
        *read += fields.len();
        let cut = *read >= HASH_FIELDS;
        if cut {
            self.report.truncated = true;
        }
        cut
    }

    fn push(&mut self, hit: ValueHit) {
        if self.report.hits.len() < self.limit {
            self.report.hits.push(hit);
        } else {
            self.report.truncated = true;
        }
    }
}

/// The search over the keys `search.key_pattern` finds (see the module).
pub(crate) async fn scan_values(
    s: &mut RedisSession,
    search: &ValueSearch,
) -> Result<ValueSearchReport> {
    let mut w = Walk::new(search);
    let pattern = scan_pattern(&search.key_pattern);
    // Redis 6+: one walk per type, the server keeping the others out.
    if s.scan_type {
        for t in SEARCHED {
            match walk(s, &mut w, &pattern, Some(t)).await {
                // Before Redis 6 SCAN has no TYPE: one walk, typing each key.
                Err(e) if t == SEARCHED[0] && w.seen.is_empty() && is_syntax(&e) => {
                    s.scan_type = false;
                    break;
                }
                r => r?,
            }
            if w.report.truncated || w.report.timed_out {
                return Ok(w.report);
            }
        }
        if s.scan_type {
            return Ok(w.report);
        }
    }
    walk(s, &mut w, &pattern, None).await?;
    Ok(w.report)
}

fn is_syntax(e: &dbine_driver::Error) -> bool {
    matches!(e, dbine_driver::Error::Query(_))
}

/// One `SCAN` walk: keys of type `only` (the server filters them), or of
/// any type, typed here with a pipelined `TYPE` each.
async fn walk(
    s: &mut RedisSession,
    w: &mut Walk<'_>,
    pattern: &str,
    only: Option<&str>,
) -> Result<()> {
    let mut cursor = "0".to_string();
    loop {
        if w.stop() {
            return Ok(());
        }
        let mut args: Vec<&[u8]> = vec![
            b"SCAN",
            cursor.as_bytes(),
            b"MATCH",
            pattern.as_bytes(),
            b"COUNT",
            SCAN_COUNT.as_bytes(),
        ];
        if let Some(t) = only {
            args.extend([b"TYPE".as_slice(), t.as_bytes()]);
        }
        let reply = s.run(&args).await?;
        let Some((next, keys)) = step(reply) else {
            return Ok(());
        };
        // SCAN may repeat a key; each is read once.
        let keys = w.take(keys);
        let typed: Vec<(Vec<u8>, String)> = match only {
            Some(t) => keys.into_iter().map(|k| (k, t.to_string())).collect(),
            None => type_each(s, keys).await?,
        };
        let strings: Vec<&Vec<u8>> = typed
            .iter()
            .filter(|(_, t)| t == "string")
            .map(|(k, _)| k)
            .collect();
        for batch in strings.chunks(MGET_BATCH) {
            if w.stop() {
                return Ok(());
            }
            read_strings(s, w, batch).await?;
        }
        for (k, _) in typed.iter().filter(|(_, t)| t == "hash") {
            if w.stop() {
                return Ok(());
            }
            read_hash(s, w, k).await?;
        }
        cursor = next;
        if cursor == "0" {
            return Ok(());
        }
    }
}

/// Each key's type, in one round trip.
async fn type_each(s: &mut RedisSession, keys: Vec<Vec<u8>>) -> Result<Vec<(Vec<u8>, String)>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipe = redis::pipe();
    for k in &keys {
        pipe.cmd("TYPE").arg(k.as_slice());
    }
    let types: Vec<Value> = pipe.query_async(&mut s.conn).await.map_err(err)?;
    Ok(keys
        .into_iter()
        .zip(types.iter().map(text))
        .filter(|(_, t)| SEARCHED.contains(&t.as_str()))
        .collect())
}

async fn read_strings(s: &mut RedisSession, w: &mut Walk<'_>, keys: &[&Vec<u8>]) -> Result<()> {
    let mut args: Vec<&[u8]> = vec![b"MGET"];
    args.extend(keys.iter().map(|k| k.as_slice()));
    let Value::Array(values) = s.run(&args).await? else {
        return Ok(());
    };
    for (k, v) in keys.iter().zip(&values) {
        if let Some(hit) = bytes(v).and_then(|b| value_hit(k, b"", b, w.search)) {
            w.push(hit);
        }
    }
    Ok(())
}

async fn read_hash(s: &mut RedisSession, w: &mut Walk<'_>, key: &[u8]) -> Result<()> {
    let name = String::from_utf8_lossy(key).into_owned();
    let mut cursor = "0".to_string();
    let mut read = 0;
    loop {
        let args: [&[u8]; 5] = [
            b"HSCAN",
            key,
            cursor.as_bytes(),
            b"COUNT",
            HSCAN_COUNT.as_bytes(),
        ];
        let Some((next, items)) = step(s.run(&args).await?) else {
            return Ok(());
        };
        let mut fields: Vec<(Vec<u8>, Vec<u8>)> = items
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[f, v]| (f.clone(), v.clone()))
            .collect();
        let cut = w.cut_fields(&mut fields, &mut read);
        for mut hit in field_hits(&name, &fields, w.search) {
            // The key as it is, not its lossy text.
            hit.table = Some(key_ref(key));
            w.push(hit);
        }
        cursor = next;
        if cut || cursor == "0" || w.stop() {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::value_search::ValueMatch;

    fn search(value: &str) -> ValueSearch {
        ValueSearch {
            value: value.into(),
            mode: ValueMatch::Contains,
            ..Default::default()
        }
    }

    #[test]
    fn field_hits_match_as_the_mode_says() {
        let fields = vec![
            (b"name".to_vec(), b"Acme".to_vec()),
            (b"city".to_vec(), b"Rosario".to_vec()),
        ];
        let hits = field_hits("k1", &fields, &search("acme"));
        assert_eq!(
            hits,
            vec![ValueHit {
                table: Some(ObjectRef {
                    kind: "key".into(),
                    schema: None,
                    name: "k1".into()
                }),
                column: "name".into(),
                kind: ValueKind::Text,
                value: "Acme".into(),
                whole: true,
                key: Vec::new(),
            }]
        );
        let mut exact = search("acm");
        exact.mode = ValueMatch::Exact;
        assert!(field_hits("k1", &fields, &exact).is_empty());
        let mut cs = search("acme");
        cs.case_sensitive = true;
        assert!(field_hits("k1", &fields, &cs).is_empty());
    }

    #[test]
    fn non_utf8_values_are_never_hits() {
        let fields = vec![(b"bin".to_vec(), vec![0xff, 0xfe])];
        assert!(field_hits("k", &fields, &search("\u{fffd}")).is_empty());
        assert!(value_hit(b"k", b"", &[0xff, 0xfe], &search("\u{fffd}")).is_none());
    }

    #[test]
    fn a_plain_pattern_contains() {
        assert_eq!(scan_pattern("user"), "*user*");
        assert_eq!(scan_pattern("user:*"), "user:*");
        assert_eq!(scan_pattern(""), "*");
        // Glob characters in plain text match only themselves.
        assert_eq!(scan_pattern("a\\b"), "*a\\\\b*");
    }

    fn walk(search: &ValueSearch) -> Walk<'_> {
        Walk::new(search)
    }

    #[test]
    fn every_key_scan_returns_counts_toward_the_cap() {
        let s = search("x");
        let mut w = walk(&s);
        // Keys of every type count, read or not; a repeated key once.
        let keys = |names: &[&str]| names.iter().map(|n| n.as_bytes().to_vec()).collect();
        assert_eq!(w.take(keys(&["a", "b", "a"])).len(), 2);
        assert_eq!(w.report.scanned, 2);
        assert_eq!(w.take(keys(&["b", "c"])).len(), 1);
        assert_eq!(w.report.scanned, 3);
        // Past the cap, nothing more is taken, and the walk stops as capped.
        w.report.scanned = SCAN_KEYS - 1;
        assert_eq!(w.take(keys(&["d", "e", "f"])), keys(&["d"]));
        assert_eq!(w.report.scanned, SCAN_KEYS);
        assert!(w.stop());
        assert!(w.report.truncated && !w.report.timed_out);
    }

    #[test]
    fn a_hash_is_read_up_to_its_cap() {
        let s = search("x");
        let mut w = walk(&s);
        let field = |i: usize| (format!("f{i}").into_bytes(), b"v".to_vec());
        let mut read = HASH_FIELDS - 2;
        let mut fields: Vec<_> = (0..5).map(field).collect();
        assert!(w.cut_fields(&mut fields, &mut read));
        assert_eq!(fields.len(), 2);
        assert_eq!(read, HASH_FIELDS);
        assert!(w.report.truncated);
        let mut w = walk(&s);
        let (mut fields, mut read) = (vec![field(0)], 0);
        assert!(!w.cut_fields(&mut fields, &mut read));
        assert_eq!((fields.len(), read), (1, 1));
        assert!(!w.report.truncated);
    }

    #[test]
    fn the_walk_always_has_a_deadline() {
        // A search with no time limit (a remote client's) still stops.
        let s = search("x");
        let w = walk(&s);
        let left = w.deadline - Instant::now();
        assert!(left <= dbine_driver::value_search::DEFAULT_TIME_LIMIT);
        assert!(left > std::time::Duration::from_secs(25));
    }

    #[test]
    fn scan_steps_read_arrays_and_maps() {
        let arr = Value::Array(vec![
            Value::BulkString(b"17".to_vec()),
            Value::Array(vec![
                Value::BulkString(b"f".to_vec()),
                Value::BulkString(b"v".to_vec()),
            ]),
        ]);
        assert_eq!(
            step(arr),
            Some(("17".into(), vec![b"f".to_vec(), b"v".to_vec()]))
        );
        let map = Value::Array(vec![
            Value::BulkString(b"0".to_vec()),
            Value::Map(vec![(
                Value::BulkString(b"f".to_vec()),
                Value::BulkString(b"v".to_vec()),
            )]),
        ]);
        assert_eq!(
            step(map),
            Some(("0".into(), vec![b"f".to_vec(), b"v".to_vec()]))
        );
        assert_eq!(step(Value::Nil), None);
    }
}
