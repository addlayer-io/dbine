//! Credentials written in server-side code (an M partition, a view, a job
//! step) don't travel with the lineage: every [`super::Mention`] line and
//! every part of an [`super::ExternalRef`] that can hold one is redacted when
//! it is serialized, so the disk cache and the UI only ever get `***`.
//!
//! What is redacted: the password of a URL's userinfo, secret query
//! parameters, `PWD=…`-like pairs of connection strings, quoted values given
//! to a name that reads as a secret (`PASSWORD = '…'`, `IDENTIFIED BY …`,
//! `Authorization="…"`), bearer tokens and command-line password flags. A
//! secret passed by position (`sp_addlogin 'name', 'value'`) can't be told
//! apart from any other argument and stays.

use serde::Serializer;
use std::borrow::Cow;

const MASK: &str = "***";

/// Names that hold a secret wherever they show (compared without case, `_` or `-`).
fn secret_name(word: &str) -> bool {
    let n = plain(word);
    [
        "password",
        "passwd",
        "secret",
        "apikey",
        "accesskey",
        "accountkey",
        "subscriptionkey",
        "authorization",
        "accesssignature",
    ]
    .iter()
    .any(|s| n.contains(s))
        || n.ends_with("pwd")
        || n.ends_with("token")
        || n == "sig"
}

/// Names that are a secret as a URL's query parameter (too common elsewhere).
fn secret_parameter(word: &str) -> bool {
    let n = plain(word);
    secret_name(word) || n.ends_with("key") || matches!(n.as_str(), "code" | "auth" | "sas")
}

fn plain(word: &str) -> String {
    word.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn skip_space(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

/// Where an unquoted value starting at `i` ends.
fn bare_end(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && !b[i].is_ascii_whitespace() && !b";&\"'()<>".contains(&b[i]) {
        i += 1;
    }
    i
}

/// The inside of a quoted (or `{braced}`) value starting at `i`, with an
/// optional `N` before it. An unterminated one (a cut line) runs to the end.
fn quoted(b: &[u8], mut i: usize) -> Option<(usize, usize)> {
    if b.get(i) == Some(&b'N') && b.get(i + 1) == Some(&b'\'') {
        i += 1;
    }
    let close = match b.get(i)? {
        b'\'' => b'\'',
        b'"' => b'"',
        b'{' => b'}',
        _ => return None,
    };
    let start = i + 1;
    let mut j = start;
    while j < b.len() {
        if b[j] == close {
            if b.get(j + 1) == Some(&close) && j > start {
                j += 2;
                continue;
            }
            return Some((start, j));
        }
        j += 1;
    }
    Some((start, b.len()))
}

/// The value of a quoted or bare token at `i`.
fn token(b: &[u8], i: usize) -> (usize, usize) {
    quoted(b, i).unwrap_or_else(|| (i, bare_end(b, i)))
}

/// The password of every `scheme://user:password@host`.
fn userinfo(s: &str, out: &mut Vec<(usize, usize)>) {
    for (i, _) in s.match_indices("://") {
        let start = i + 3;
        let rest = &s[start..];
        let end = rest
            .find(|c: char| c.is_whitespace() || "/?#\"';".contains(c))
            .unwrap_or(rest.len());
        let Some(at) = rest[..end].rfind('@') else {
            continue;
        };
        if let Some(colon) = rest[..at].find(':') {
            out.push((start + colon + 1, start + at));
        }
    }
}

/// The value a secret name at `a..e` is given, if the text gives it one.
fn value_of(b: &[u8], a: usize, e: usize, word: &str) -> Option<(usize, usize)> {
    // `?sig=…`: a query parameter.
    if a > 0 && matches!(b[a - 1], b'?' | b'&') && b.get(e) == Some(&b'=') {
        let mut end = e + 1;
        while end < b.len() && !b[end].is_ascii_whitespace() && !b"&#\"';)".contains(&b[end]) {
            end += 1;
        }
        return secret_parameter(word).then_some((e + 1, end));
    }
    if !secret_name(word) {
        return None;
    }
    // `--password value`.
    if word.starts_with("--") && b.get(e).is_some_and(u8::is_ascii_whitespace) {
        let v = skip_space(b, e);
        return (b.get(v) != Some(&b'-')).then(|| token(b, v));
    }
    // The name may be quoted or bracketed itself (`"password": …`, `[Password] = …`).
    let mut j = e;
    if matches!(b.get(j), Some(b'"' | b'\'' | b']')) {
        j += 1;
    }
    let before_sep = skip_space(b, j);
    let (sep, after_sep) = match (b.get(before_sep), b.get(before_sep + 1)) {
        (Some(b':'), Some(b':')) => (None, before_sep),
        (Some(b':' | b'='), Some(b'=' | b'>')) => (Some(b'='), before_sep + 2),
        (Some(&c @ (b':' | b'=')), _) => (Some(c), before_sep + 1),
        _ => (None, before_sep),
    };
    let v = skip_space(b, after_sep);
    // Without a separator only a quoted literal after a space is a value (`PASSWORD '…'`).
    if sep.is_none() {
        let spaced = j == e && v > e;
        return if spaced { quoted(b, v) } else { None };
    }
    if let Some(q) = quoted(b, v) {
        return Some(q);
    }
    // An unquoted value: a connection string's or a flag's (`;PWD=…`), not code (`a.pwd = b`).
    let tight = before_sep == e && v == after_sep;
    let listed = b[..a].iter().rev().find(|c| !c.is_ascii_whitespace()) == Some(&b';');
    let header = plain(word) == "authorization";
    if !(tight || listed || header) || matches!(b.get(v), Some(b'@' | b'$' | b':' | b'*' | b'?')) {
        return None;
    }
    let mut end = bare_end(b, v);
    if b[v..end].eq_ignore_ascii_case(b"bearer") || b[v..end].eq_ignore_ascii_case(b"basic") {
        end = bare_end(b, skip_space(b, end));
    }
    Some((v, end))
}

/// `s` without the credentials written in it.
pub fn redact_secrets(s: &str) -> Cow<'_, str> {
    let b = s.as_bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    userinfo(s, &mut spans);
    let lower = s.to_ascii_lowercase();
    let sql_tool = ["sqlcmd", "bcp", "osql"].iter().any(|t| lower.contains(t));
    let mut i = 0;
    while i < b.len() {
        if !is_word(b[i]) {
            i += 1;
            continue;
        }
        let a = i;
        while i < b.len() && is_word(b[i]) {
            i += 1;
        }
        let word = &s[a..i];
        if word.eq_ignore_ascii_case("identified") {
            let by = skip_space(b, i);
            if b.get(by..by + 2)
                .is_some_and(|w| w.eq_ignore_ascii_case(b"by"))
            {
                let mut v = skip_space(b, by + 2);
                if b.get(v..v + 6)
                    .is_some_and(|w| w.eq_ignore_ascii_case(b"values"))
                {
                    v = skip_space(b, v + 6);
                }
                spans.push(token(b, v));
            }
        } else if word.eq_ignore_ascii_case("bearer") {
            let v = skip_space(b, i);
            let end = bare_end(b, v);
            if v > i && end - v >= 8 && b[v..end].iter().any(u8::is_ascii_digit) {
                spans.push((v, end));
            }
        } else if sql_tool && word == "-P" {
            spans.push(token(b, skip_space(b, i)));
        } else if let Some(span) = value_of(b, a, i, word) {
            spans.push(span);
        }
    }
    spans.retain(|&(from, to)| to > from && &s[from..to] != MASK);
    if spans.is_empty() {
        return Cow::Borrowed(s);
    }
    spans.sort_unstable();
    let mut out = String::with_capacity(s.len());
    let mut done = 0;
    for (from, to) in spans {
        if from < done {
            done = done.max(to);
            continue;
        }
        out.push_str(&s[done..from]);
        out.push_str(MASK);
        done = to;
    }
    out.push_str(&s[done..]);
    Cow::Owned(out)
}

pub(super) fn text<S: Serializer>(v: &str, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&redact_secrets(v))
}

pub(super) fn optional<S: Serializer>(v: &Option<String>, s: S) -> Result<S::Ok, S::Error> {
    match v {
        Some(v) => s.serialize_some(&redact_secrets(v)),
        None => s.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ExternalRef, Mention};
    use super::*;

    #[test]
    fn credentials_written_in_code_are_masked() {
        for (code, secret) in [
            (
                r#"Odbc.Query("dsn=Ventas;uid=ana;PWD=secreto", "select 1")"#,
                "secreto",
            ),
            (
                r#"Odbc.Query("dsn=x; Password = hunter2;uid=a")"#,
                "hunter2",
            ),
            (r#"Odbc.DataSource("Driver={X};PWD={se;cr}")"#, "se;cr"),
            (
                r#"Web.Contents("https://a.example.com/f?sv=1&sig=secreto")"#,
                "secreto",
            ),
            (
                r#"Web.Contents("https://a.example.com/f?api_key=SECRET")"#,
                "SECRET",
            ),
            (
                r#"Web.Contents("https://ana:hunter2@a.example.com/f")"#,
                "hunter2",
            ),
            (
                r#"[Headers=[Authorization="Bearer eyJ0abc123"]]"#,
                "eyJ0abc123",
            ),
            (
                "curl -H 'Authorization: Bearer eyJ0abc123' https://x",
                "eyJ0abc123",
            ),
            ("CREATE LOGIN ana WITH PASSWORD = N'Pa55 w''ord'", "Pa55"),
            ("CREATE USER ana PASSWORD 'hunter2'", "hunter2"),
            ("CREATE USER ana IDENTIFIED BY hunter2", "hunter2"),
            ("CREATE USER ana IDENTIFIED BY 'hunter2'", "hunter2"),
            (
                "EXEC sp_addlinkedsrvlogin @rmtpassword = 'hunter2'",
                "hunter2",
            ),
            (
                "CREDENTIAL c WITH IDENTITY='x', SECRET='sv=2&sig=abc'",
                "sig=abc",
            ),
            (
                "sqlcmd -S srv -U sa -P hunter2 -Q \"exec dbo.p\"",
                "hunter2",
            ),
            ("loader --password hunter2 --table dbo.t", "hunter2"),
            ("tool --token=abc123def", "abc123def"),
            (r#"{"client_secret": "hunter2"}"#, "hunter2"),
            (
                "SELECT * FROM OPENROWSET('SQLNCLI','Server=s;Uid=a;Pwd=hunter2;', 'q')",
                "hunter2",
            ),
        ] {
            let out = redact_secrets(code);
            assert!(!out.contains(secret), "{code} -> {out}");
            assert!(out.contains(MASK), "{code} -> {out}");
        }
    }

    #[test]
    fn code_without_credentials_stays_as_written() {
        for code in [
            "EXEC dbo.sp_cargar @dia = 1;",
            "SELECT u.id FROM dbo.password_resets u WHERE u.token_id = @token",
            "UPDATE dbo.users SET password = @password WHERE id = 1",
            "WHERE a.password = b.password",
            "RAISERROR('Wrong password', 16, 1)",
            "SELECT password::text, 'password', 'x' FROM t",
            "Sql.Database(\"sql.corp.local,1433\", \"dw\")",
            "abfss://container@account.dfs.core.windows.net/path",
            "https://adb-1.azuredatabricks.net/?o=123",
            "PRIMARY KEY (id)",
            "-- año: señal",
        ] {
            assert_eq!(redact_secrets(code), code);
        }
    }

    #[test]
    fn a_serialized_mention_or_source_holds_no_secret() {
        let m = Mention {
            line: 1,
            text: r#"Odbc.Query("dsn=x;PWD=secreto", "select * from t")"#.into(),
            dynamic: false,
        };
        let source = ExternalRef {
            server: Some("https://ana:secreto@host/api".into()),
            detail: Some("https://host/f?sig=secreto".into()),
            name: Some("data?token=secreto".into()),
            mentions: vec![m],
            ..Default::default()
        };
        let json = serde_json::to_string(&source).unwrap();
        assert!(!json.contains("secreto"), "{json}");
    }
}
