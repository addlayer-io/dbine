//! What Oracle reports about how long a statement takes (#231):
//!
//! - [`dbine_driver::Session::own_process_id`]: `sid,serial#`, as
//!   `processes` lists the session (the client knows both since it logged
//!   in: no query).
//! - [`dbine_driver::Session::statement_progress`]: that session's
//!   `V$SESSION_LONGOPS` row still under way (`totalwork > 0`, `sofar <
//!   totalwork`) of the SQL execution it's in (`sql_id`, `sql_exec_id`,
//!   `sql_exec_start`, 11.2+): `sofar / totalwork`, `time_remaining` (s)
//!   and `opname` with its target as the phase. Table and index scans,
//!   sorts, hash joins… and whatever a PL/SQL block reports with
//!   `DBMS_APPLICATION_INFO.SET_SESSION_LONGOPS` while it's the one
//!   running (not while a statement inside it runs). Rows of earlier
//!   executions stay in the view, unfinished when they stopped early (a
//!   scan cut by ROWNUM, a cancel): the execution tells them apart.
//! - [`dbine_driver::Session::statement_stats`]: `elapsed_time /
//!   executions` (µs) of the statement's cursors in `V$SQL`, found by
//!   `sql_id`, which is the hash of the exact text Oracle received: it's
//!   computed here (MD5, as the server does) for the text as written,
//!   without its final `;` and with one, so the lookup goes through the
//!   view's index instead of comparing every cursor's text.
//!
//! Both reads need the V$ views (SELECT_CATALOG_ROLE or SELECT ANY
//! DICTIONARY): without them, or when the server refuses them for any other
//! reason, nothing is reported. Only a lost connection is an error.

use crate::monitor::{num, rows, txt};
use crate::processes::within;
use crate::{db_code, err};
use dbine_driver::{Result, StatementProgress, StatementStats};
use oracledb::Connection;
use serde_json::Value;
use std::time::Duration;

/// Longest a progress read may take: it's polled every 2 s.
const PROGRESS_LIMIT: Duration = Duration::from_secs(2);
/// Longest a stats read may take (the app waits 1.5 s at most).
const STATS_LIMIT: Duration = Duration::from_millis(1500);

/// A read the server refused (no grant on the V$ views…) reports nothing;
/// a lost connection stays an error.
fn quiet<T>(what: &str, r: std::result::Result<Option<T>, oracledb::Error>) -> Result<Option<T>> {
    match r {
        Err(e) if db_code(&e).is_some() => {
            tracing::debug!("oracle: {what} not read: {e}");
            Ok(None)
        }
        Err(e) => Err(err(e)),
        Ok(v) => Ok(v),
    }
}

pub(crate) fn own_id(c: &Connection) -> Result<Option<String>> {
    let sid = c.session_id().map_err(err)?;
    let serial = c.serial_num().map_err(err)?;
    Ok(Some(format!("{sid},{serial}")))
}

// ---------------------------------------------------------------------------
// Progress

/// The long operation session `sid,serial` has under way in the SQL
/// execution it's in.
fn progress_sql(sid: u32, serial: u32) -> String {
    format!(
        "SELECT * FROM (
           SELECT l.opname, l.target, l.target_desc, l.sofar, l.totalwork, l.time_remaining
             FROM v$session_longops l
             JOIN v$session s ON s.sid = l.sid AND s.serial# = l.serial#
            WHERE l.sid = {sid} AND l.serial# = {serial}
              AND l.totalwork > 0 AND l.sofar < l.totalwork
              AND s.status = 'ACTIVE'
              AND l.sql_id = s.sql_id AND l.sql_exec_id = s.sql_exec_id
              AND l.sql_exec_start = s.sql_exec_start
            ORDER BY l.last_update_time DESC)
         WHERE ROWNUM = 1"
    )
}

/// One `V$SESSION_LONGOPS` row (opname, target, target_desc, sofar,
/// totalwork, time_remaining).
fn progress_of(r: &[Value]) -> Option<StatementProgress> {
    let text = |i: usize| {
        r.get(i)
            .and_then(txt)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let (sofar, total) = (r.get(3).and_then(num)?, r.get(4).and_then(num)?);
    if total <= 0.0 {
        return None;
    }
    let opname = text(0);
    let target = text(1).or_else(|| text(2));
    let phase = match (opname, target) {
        (Some(o), Some(t)) => Some(format!("{o}: {t}")),
        (o, t) => o.or(t),
    };
    Some(StatementProgress {
        percent: Some((sofar / total * 100.0).clamp(0.0, 100.0)),
        // NULL until the operation has done some of its work.
        remaining_ms: r
            .get(5)
            .and_then(num)
            .filter(|s| *s >= 0.0)
            .map(|s| (s * 1000.0) as u64),
        phase,
        source: "v$session_longops".into(),
    })
}

pub(crate) fn progress(c: &Connection, id: &str) -> Result<Option<StatementProgress>> {
    let (sid, serial) = crate::blocking::session_id(id)?;
    within(c, PROGRESS_LIMIT, || {
        quiet(
            "v$session_longops",
            rows(c, &progress_sql(sid, serial)).map(|r| r.first().and_then(|r| progress_of(r))),
        )
    })
}

// ---------------------------------------------------------------------------
// Statistics

/// MD5 (RFC 1321), for [`sql_id`].
fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut msg = input.to_vec();
    let bits = (input.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_le_bytes());
    let mut h: [u32; 4] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476];
    for chunk in msg.chunks(64) {
        let m: Vec<u32> = chunk
            .chunks(4)
            .map(|w| u32::from_le_bytes([w[0], w[1], w[2], w[3]]))
            .collect();
        let [mut a, mut b, mut c, mut d] = h;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d]) {
            *x = x.wrapping_add(y);
        }
    }
    let mut out = [0u8; 16];
    for (i, w) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    out
}

/// The `sql_id` Oracle gives `text`: the last 64 bits of the MD5 of the
/// text and a NUL, in base 32.
fn sql_id(text: &str) -> String {
    const DIGITS: &[u8; 32] = b"0123456789abcdfghjkmnpqrstuvwxyz";
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let h = md5(&bytes);
    let word = |i: usize| u64::from(u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]));
    let mut n = (word(8) << 32) | word(12);
    let mut id = [b'0'; 13];
    for slot in id.iter_mut().rev() {
        *slot = DIGITS[(n % 32) as usize];
        n /= 32;
    }
    String::from_utf8_lossy(&id).into_owned()
}

/// The texts Oracle may have received for `sql`: as written, without its
/// final `;` (a SQL statement) and with one (a PL/SQL block).
fn texts(sql: &str) -> Vec<String> {
    let written = sql.trim();
    let mut bare = written;
    while let Some(rest) = bare.strip_suffix(';') {
        bare = rest.trim_end();
    }
    let mut out = Vec::new();
    for t in [written.to_string(), bare.to_string(), format!("{bare};")] {
        if !bare.is_empty() && !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// The cursors of those texts: their executions and elapsed time (µs).
fn stats_sql(ids: &[String]) -> String {
    let list: Vec<String> = ids.iter().map(|id| format!("'{id}'")).collect();
    format!(
        "SELECT SUM(executions), SUM(elapsed_time) FROM v$sql WHERE sql_id IN ({})",
        list.join(", ")
    )
}

/// The record from (executions, elapsed µs): nothing without executions.
fn stats_of(r: &[Value]) -> Option<StatementStats> {
    let runs = r.first().and_then(num).filter(|n| *n >= 1.0)?;
    let elapsed_us = r.get(1).and_then(num).unwrap_or(0.0).max(0.0);
    Some(StatementStats {
        mean_ms: (elapsed_us / runs / 1000.0).round() as u64,
        executions: runs as u64,
        source: "v$sql".into(),
    })
}

pub(crate) fn stats(c: &Connection, sql: &str) -> Result<Option<StatementStats>> {
    let ids: Vec<String> = texts(sql).iter().map(|t| sql_id(t)).collect();
    if ids.is_empty() {
        return Ok(None);
    }
    within(c, STATS_LIMIT, || {
        quiet(
            "v$sql",
            rows(c, &stats_sql(&ids)).map(|r| r.first().and_then(|r| stats_of(r))),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn md5_follows_rfc_1321() {
        let hex = |b: [u8; 16]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            hex(md5(b"message digest")),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            hex(md5(b"The quick brown fox jumps over the lazy dog")),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        // Two blocks.
        assert_eq!(
            hex(md5("1234567890".repeat(8).as_bytes())),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn sql_ids_are_oracles() {
        // DBMS_SQL_TRANSLATOR.SQL_ID on Oracle 23ai for the same texts.
        assert_eq!(sql_id("SELECT 1 FROM dual"), "89camvzd2vfu8");
        assert_eq!(sql_id("select * from dual"), "a5ks9fhw2v9s1");
        assert_eq!(sql_id("SELECT 1 FROM dual").len(), 13);
    }

    #[test]
    fn texts_with_and_without_the_semicolon() {
        assert_eq!(
            texts(" SELECT 1 FROM dual ;\n"),
            [
                "SELECT 1 FROM dual ;",
                "SELECT 1 FROM dual",
                "SELECT 1 FROM dual;"
            ]
        );
        assert_eq!(
            texts("BEGIN NULL; END;"),
            ["BEGIN NULL; END;", "BEGIN NULL; END"]
        );
        assert_eq!(
            texts("SELECT 1 FROM dual"),
            ["SELECT 1 FROM dual", "SELECT 1 FROM dual;"]
        );
        assert!(texts(" ; ").is_empty());
        let sql = stats_sql(&["89camvzd2vfu8".into(), "a5ks9fhw2v9s1".into()]);
        assert_eq!(
            sql,
            "SELECT SUM(executions), SUM(elapsed_time) FROM v$sql WHERE sql_id IN ('89camvzd2vfu8', 'a5ks9fhw2v9s1')"
        );
    }

    #[test]
    fn stats_rows_in_ms() {
        let s = stats_of(&[json!(4), json!(10_000_000)]).unwrap();
        assert_eq!(
            s,
            StatementStats {
                mean_ms: 2500,
                executions: 4,
                source: "v$sql".into()
            }
        );
        // SUM over no cursors, or cursors parsed but never run.
        assert_eq!(stats_of(&[Value::Null, Value::Null]), None);
        assert_eq!(stats_of(&[json!(0), json!(0)]), None);
        assert_eq!(stats_of(&[json!("3"), Value::Null]).unwrap().mean_ms, 0);
    }

    #[test]
    fn progress_reads_the_current_executions_long_operation() {
        let sql = progress_sql(51, 4242);
        assert!(sql.contains("WHERE l.sid = 51 AND l.serial# = 4242"));
        assert!(
            sql.contains("l.sofar < l.totalwork") && sql.contains("l.sql_exec_id = s.sql_exec_id")
        );
        let p = progress_of(&[
            json!("Table Scan"),
            json!("SCOTT.BIG"),
            Value::Null,
            json!(250),
            json!(1000),
            json!(36),
        ])
        .unwrap();
        assert_eq!(
            p,
            StatementProgress {
                percent: Some(25.0),
                remaining_ms: Some(36_000),
                phase: Some("Table Scan: SCOTT.BIG".into()),
                source: "v$session_longops".into(),
            }
        );
        // An application's own: no object, its description; no estimate yet.
        let p = progress_of(&[
            json!("Carga"),
            Value::Null,
            json!("clientes"),
            json!(0),
            json!(10),
            Value::Null,
        ])
        .unwrap();
        assert_eq!(p.phase.as_deref(), Some("Carga: clientes"));
        assert_eq!((p.percent, p.remaining_ms), (Some(0.0), None));
        assert_eq!(
            progress_of(&[
                json!("x"),
                Value::Null,
                Value::Null,
                json!(1),
                json!(0),
                Value::Null
            ]),
            None
        );
        assert_eq!(progress_of(&[]), None);
    }
}
