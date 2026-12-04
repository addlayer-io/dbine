//! "Buscar en la base" › Datos on etcd (docs/search.md): the keys under the
//! key search's prefix (inside the connection's prefix) are read with
//! their values, a page at a time, and the values are checked in DBine.
//! The walk stops at the search's hits, at [`SCAN_KEYS`] keys or at its
//! time limit, and answers what it found.

use crate::command::prefix_end;
use crate::{b64, unb64, EtcdSession};
use dbine_driver::value_search::{
    snippet, value_matches, ValueHit, ValueKind, ValueSearch, ValueSearchReport, SCAN_KEYS,
};
use dbine_driver::{kinds, ObjectRef, Result};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

/// Keys (with their values) read per range request.
const PAGE: &str = "1000";

/// The range `[from, end)` the key search's text reads: the keys starting
/// with it, inside the connection's prefix; every key when both are empty.
pub(crate) fn key_range(prefix: Option<&str>, pattern: &str) -> (Vec<u8>, Vec<u8>) {
    let wanted = format!("{}{}", prefix.unwrap_or(""), pattern.trim());
    if wanted.is_empty() {
        (vec![0], vec![0])
    } else {
        (wanted.as_bytes().to_vec(), prefix_end(wanted.as_bytes()))
    }
}

/// A hit on `key`'s value; `None` when it isn't text (UTF-8) or doesn't
/// hold the searched value.
pub(crate) fn value_hit(key: &[u8], value: &[u8], search: &ValueSearch) -> Option<ValueHit> {
    let text = std::str::from_utf8(value).ok()?;
    if !value_matches(&Value::String(text.into()), ValueKind::Text, search) {
        return None;
    }
    let (shown, whole) = snippet(text, &search.value);
    Some(ValueHit {
        table: Some(ObjectRef {
            kind: kinds::KEY.into(),
            schema: None,
            name: String::from_utf8_lossy(key).into_owned(),
        }),
        column: String::new(),
        kind: ValueKind::Text,
        value: shown,
        whole,
        key: Vec::new(),
    })
}

/// The search over the keys `search.key_pattern` finds (see the module).
pub(crate) async fn scan_values(
    s: &mut EtcdSession,
    search: &ValueSearch,
) -> Result<ValueSearchReport> {
    let limit = search.row_limit() as usize;
    let deadline = (search.time_limit_ms > 0)
        .then(|| Instant::now() + Duration::from_millis(search.time_limit_ms));
    let (mut from, end) = key_range(s.prefix.as_deref(), &search.key_pattern);
    let mut report = ValueSearchReport::default();
    loop {
        if report.scanned >= SCAN_KEYS {
            report.truncated = true;
            break;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            report.timed_out = true;
            break;
        }
        let r = s
            .call(
                "/v3/kv/range",
                json!({"key": b64(&from), "range_end": b64(&end), "limit": PAGE}),
            )
            .await?;
        let kvs: &[Value] = r
            .get("kvs")
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice);
        for kv in kvs {
            report.scanned += 1;
            let key = unb64(kv.get("key"));
            if let Some(hit) = value_hit(&key, &unb64(kv.get("value")), search) {
                if report.hits.len() >= limit {
                    report.truncated = true;
                    return Ok(report);
                }
                report.hits.push(hit);
            }
        }
        let more = r.get("more").and_then(Value::as_bool).unwrap_or(false);
        match kvs.last() {
            Some(last) if more => {
                from = unb64(last.get("key"));
                from.push(0);
            }
            _ => break,
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::value_search::ValueMatch;

    #[test]
    fn the_pattern_is_a_prefix_in_the_connection_prefix() {
        assert_eq!(
            key_range(Some("/app/"), "cfg"),
            (b"/app/cfg".to_vec(), b"/app/cfh".to_vec())
        );
        assert_eq!(
            key_range(Some("/app/"), ""),
            (b"/app/".to_vec(), b"/app0".to_vec())
        );
        assert_eq!(key_range(None, "  "), (vec![0], vec![0]));
    }

    #[test]
    fn values_match_as_the_mode_says() {
        let s = ValueSearch {
            value: "acme".into(),
            mode: ValueMatch::Contains,
            ..Default::default()
        };
        let hit = value_hit(b"/a/k", b"Acme Corp", &s).unwrap();
        assert_eq!(hit.table.as_ref().unwrap().name, "/a/k");
        assert_eq!(hit.table.as_ref().unwrap().kind, "key");
        assert_eq!(
            (hit.column.as_str(), hit.value.as_str(), hit.whole),
            ("", "Acme Corp", true)
        );
        let exact = ValueSearch {
            mode: ValueMatch::Exact,
            ..s.clone()
        };
        assert!(value_hit(b"/a/k", b"Acme Corp", &exact).is_none());
        // Values that aren't text are never hits.
        assert!(value_hit(b"/a/b", &[0xff, 0xfe], &s).is_none());
    }
}
