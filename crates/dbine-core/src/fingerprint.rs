//! Fingerprints of a statement, to recognize it across runs (the estimated
//! time, `statement_times`).
//!
//! - **Exact:** the statement with its comments (`--`, `/* */`) removed, its
//!   whitespace collapsed to one space, trimmed and without the trailing
//!   `;`. String literals and quoted identifiers are kept as written.
//! - **Loose:** the same, with string and number literals and the editor's
//!   `:name` parameters replaced by `?`, and `IN (?, ?, …)` collapsed to
//!   `IN (?)`: the same statement with other values ("similar"). So a
//!   query asked about with its `:name` unfilled matches its runs, which
//!   had the values written in.
//!
//! Both are the SHA-256 (hex) of that text. Comment markers inside a string
//! literal or a quoted identifier are text, not comments.

use crate::state::text_hash as hash;

/// A statement's two fingerprints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub exact: String,
    pub loose: String,
}

/// The fingerprints of `sql`, or `None` when it holds nothing but comments
/// and whitespace.
pub fn fingerprint(sql: &str) -> Option<Fingerprint> {
    let exact = canonical(sql, false);
    if exact.is_empty() {
        return None;
    }
    Some(Fingerprint {
        exact: hash(&exact),
        loose: hash(&canonical(sql, true)),
    })
}

/// The exact fingerprint's text (before hashing).
pub fn exact_text(sql: &str) -> String {
    canonical(sql, false)
}

/// The loose fingerprint's text (before hashing).
pub fn loose_text(sql: &str) -> String {
    canonical(sql, true)
}

/// A character that continues a word (identifier, keyword, parameter): a
/// digit right after one is part of the name (`t1`, `$1`, `@p2`), not a
/// number.
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '$' | '@' | '#')
}

/// The text `fingerprint` hashes: see the module's doc.
fn canonical(sql: &str, loose: bool) -> String {
    let s: Vec<char> = sql.chars().collect();
    let n = s.len();
    let mut out = String::with_capacity(sql.len());
    let mut space = false;
    let mut i = 0;
    while i < n {
        let c = s[i];
        let next = s.get(i + 1).copied();
        if c.is_whitespace() {
            space = true;
            i += 1;
            continue;
        }
        if c == '-' && next == Some('-') {
            while i < n && s[i] != '\n' {
                i += 1;
            }
            space = true;
            continue;
        }
        if c == '/' && next == Some('*') {
            i = block_comment_end(&s, i);
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        let prev = out.chars().next_back();
        match c {
            '\'' => {
                let end = quoted_end(&s, i, '\'');
                if loose {
                    drop_string_prefix(&mut out);
                    out.push('?');
                } else {
                    out.extend(&s[i..end]);
                }
                i = end;
            }
            '"' | '`' => {
                let end = quoted_end(&s, i, c);
                out.extend(&s[i..end]);
                i = end;
            }
            // A `:name` / `:1` parameter (never a `::` cast or `:=`).
            ':' if loose
                && prev != Some(':')
                && next.is_some_and(|d| d.is_alphanumeric() || d == '_') =>
            {
                i += 1;
                while i < n && word_char(s[i]) {
                    i += 1;
                }
                out.push('?');
            }
            '$' if !prev.is_some_and(word_char) => match dollar_quoted_end(&s, i) {
                Some(end) => {
                    if loose {
                        out.push('?');
                    } else {
                        out.extend(&s[i..end]);
                    }
                    i = end;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            },
            _ if loose
                && !prev.is_some_and(word_char)
                && (c.is_ascii_digit()
                    || (c == '.' && next.is_some_and(|d| d.is_ascii_digit()))) =>
            {
                i = number_end(&s, i);
                out.push('?');
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    while out.ends_with(';') || out.ends_with(' ') {
        out.pop();
    }
    if loose {
        collapse_in_lists(&out)
    } else {
        out
    }
}

/// Past the `*/` closing the comment at `i` (nested ones count, as in
/// PostgreSQL), or the end of the text.
fn block_comment_end(s: &[char], mut i: usize) -> usize {
    let mut depth = 0usize;
    while i < s.len() {
        if s[i] == '/' && s.get(i + 1) == Some(&'*') {
            depth += 1;
            i += 2;
        } else if s[i] == '*' && s.get(i + 1) == Some(&'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    s.len()
}

/// Past the quote closing the one at `i` (a doubled quote is one inside the
/// text), or the end of the text.
fn quoted_end(s: &[char], i: usize, q: char) -> usize {
    let mut j = i + 1;
    while j < s.len() {
        if s[j] == q {
            if s.get(j + 1) == Some(&q) {
                j += 2;
                continue;
            }
            return j + 1;
        }
        j += 1;
    }
    s.len()
}

/// A PostgreSQL dollar-quoted string at `i` (`$$…$$`, `$tag$…$tag$`): past
/// its closing delimiter (or the end of the text). `None` when `$` doesn't
/// open one (`$1`, a lone `$`).
fn dollar_quoted_end(s: &[char], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < s.len() && (s[j].is_alphanumeric() || s[j] == '_') {
        j += 1;
    }
    if s.get(j) != Some(&'$') || s.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    let tag = &s[i..=j];
    let mut k = j + 1;
    while k + tag.len() <= s.len() {
        if &s[k..k + tag.len()] == tag {
            return Some(k + tag.len());
        }
        k += 1;
    }
    Some(s.len())
}

/// Past the number at `i`: digits, a decimal part, an exponent, or a hex
/// literal (`0x1F`).
fn number_end(s: &[char], i: usize) -> usize {
    let digit = |k: usize| s.get(k).is_some_and(|c| c.is_ascii_digit());
    let mut j = i;
    if s[j] == '0' && matches!(s.get(j + 1), Some('x' | 'X')) {
        j += 2;
        while s.get(j).is_some_and(|c| c.is_ascii_hexdigit()) {
            j += 1;
        }
        return j;
    }
    while digit(j) {
        j += 1;
    }
    if s.get(j) == Some(&'.') {
        j += 1;
        while digit(j) {
            j += 1;
        }
    }
    if matches!(s.get(j), Some('e' | 'E'))
        && (digit(j + 1) || (matches!(s.get(j + 1), Some('+' | '-')) && digit(j + 2)))
    {
        j += 2;
        while digit(j) {
            j += 1;
        }
    }
    j
}

/// A string literal's prefix (`N'…'`, `E'…'`, `X'…'`, `B'…'`) goes with
/// it: `N?` and `?` are the same value.
fn drop_string_prefix(out: &mut String) {
    let mut tail = out.chars().rev();
    let (Some(p), before) = (tail.next(), tail.next()) else {
        return;
    };
    if matches!(p, 'N' | 'n' | 'E' | 'e' | 'X' | 'x' | 'B' | 'b') && !before.is_some_and(word_char)
    {
        out.pop();
    }
}

/// `IN (?, ?, ?)` → `IN (?)`, whatever the spaces (`IN(?)` too).
fn collapse_in_lists(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '(' && follows_in(&out) {
            if let Some(end) = placeholder_list_end(&c, i) {
                out.truncate(out.trim_end().len());
                out.push_str(" (?)");
                i = end;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// `out` ends with the word `IN` (and maybe a space).
fn follows_in(out: &str) -> bool {
    let t = out.trim_end();
    let Some(head) = t
        .strip_suffix("IN")
        .or_else(|| t.strip_suffix("in"))
        .or_else(|| t.strip_suffix("In"))
        .or_else(|| t.strip_suffix("iN"))
    else {
        return false;
    };
    !head.chars().next_back().is_some_and(word_char)
}

/// Past the `)` of a list of `?` only, opened at `i`.
fn placeholder_list_end(c: &[char], i: usize) -> Option<usize> {
    let mut j = i + 1;
    let skip = |j: &mut usize| {
        while c.get(*j) == Some(&' ') {
            *j += 1;
        }
    };
    loop {
        skip(&mut j);
        if c.get(j) != Some(&'?') {
            return None;
        }
        j += 1;
        skip(&mut j);
        match c.get(j) {
            Some(',') => j += 1,
            Some(')') => return Some(j + 1),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_whitespace_and_the_terminator_go() {
        let a = "  SELECT a,\n\tb -- the columns\nFROM t /* all */ WHERE x = 1 ;  ";
        assert_eq!(exact_text(a), "SELECT a, b FROM t WHERE x = 1");
        assert_eq!(
            fingerprint(a),
            fingerprint("SELECT a, b FROM t WHERE x = 1")
        );
        assert_eq!(exact_text("SELECT 1;;"), "SELECT 1");
        // A comment between two words still separates them.
        assert_eq!(exact_text("SELECT/*x*/1"), "SELECT 1");
        // Nested block comments (PostgreSQL).
        assert_eq!(exact_text("SELECT /* a /* b */ c */ 1"), "SELECT 1");
        // An unclosed comment runs to the end.
        assert_eq!(exact_text("SELECT 1 /* open"), "SELECT 1");
    }

    #[test]
    fn nothing_but_comments_has_no_fingerprint() {
        assert_eq!(fingerprint("  -- nothing\n/* here */ ;"), None);
        assert_eq!(fingerprint(""), None);
    }

    #[test]
    fn comment_markers_inside_strings_are_text() {
        assert_eq!(
            exact_text("SELECT '--a', '/* b */' -- c"),
            "SELECT '--a', '/* b */'"
        );
        assert_ne!(fingerprint("SELECT '--a'"), fingerprint("SELECT '--b'"));
        // Doubled quotes stay inside the literal.
        assert_eq!(
            exact_text("SELECT 'it''s -- not a comment'"),
            "SELECT 'it''s -- not a comment'"
        );
        // Quoted identifiers too.
        assert_eq!(
            exact_text("SELECT \"a -- b\", `c /* d` FROM t"),
            "SELECT \"a -- b\", `c /* d` FROM t"
        );
        // Dollar quotes (PostgreSQL bodies).
        assert_eq!(
            exact_text("DO $$ BEGIN -- keep\n  NULL; END $$;"),
            "DO $$ BEGIN -- keep\n  NULL; END $$"
        );
        assert_eq!(
            exact_text("SELECT $f$ a /* b */ $f$"),
            "SELECT $f$ a /* b */ $f$"
        );
    }

    #[test]
    fn whitespace_inside_strings_is_kept_in_the_exact_one() {
        assert_ne!(fingerprint("SELECT 'a  b'"), fingerprint("SELECT 'a b'"));
        assert_eq!(
            fingerprint("SELECT 'a  b'").map(|f| f.loose),
            fingerprint("SELECT 'a b'").map(|f| f.loose)
        );
    }

    #[test]
    fn literals_become_placeholders_in_the_loose_one() {
        assert_eq!(
            loose_text("SELECT * FROM t WHERE id = 42 AND name = 'Ana' AND p > 3.5e-2"),
            "SELECT * FROM t WHERE id = ? AND name = ? AND p > ?"
        );
        assert_eq!(
            loose_text("SELECT .5, 0x1F, N'x', E'y'"),
            "SELECT ?, ?, ?, ?"
        );
        // Digits in names and parameters are not numbers.
        assert_eq!(
            loose_text("SELECT c1 FROM t2 WHERE a = $1 AND b = @p2"),
            "SELECT c1 FROM t2 WHERE a = $1 AND b = @p2"
        );
        assert_eq!(loose_text("SELECT $$ body $$"), "SELECT ?");
        // A word ending in N before a string isn't a prefix.
        assert_eq!(loose_text("SELECT 1 AS 'x'"), "SELECT ? AS ?");
        assert_eq!(loose_text("WHERE an'x'"), "WHERE an?");
        let a = fingerprint("EXEC dbo.report @from = '2026-01-01', @n = 10").unwrap();
        let b = fingerprint("EXEC dbo.report @from = '2026-12-01', @n = 250").unwrap();
        assert_ne!(a.exact, b.exact);
        assert_eq!(a.loose, b.loose);
    }

    #[test]
    fn unfilled_parameters_match_the_values_they_ran_with() {
        // The editor asks about the text with `:name`; the run had literals.
        let asked = fingerprint("SELECT * FROM t WHERE id = :id AND d > :desde").unwrap();
        let ran = fingerprint("SELECT * FROM t WHERE id = 42 AND d > '2026-01-01'").unwrap();
        assert_ne!(asked.exact, ran.exact);
        assert_eq!(asked.loose, ran.loose);
        assert_eq!(
            loose_text("WHERE a = :1 AND b IN (:x, :y)"),
            "WHERE a = ? AND b IN (?)"
        );
        // Exact keeps it as written.
        assert_eq!(exact_text("WHERE a = :id"), "WHERE a = :id");
        // Casts, assignments and labels aren't parameters.
        assert_eq!(
            loose_text("SELECT a::int, @v := 1"),
            "SELECT a::int, @v := ?"
        );
        assert_eq!(loose_text("SELECT ':x'"), "SELECT ?");
    }

    #[test]
    fn in_lists_collapse_whatever_their_length() {
        assert_eq!(
            loose_text("SELECT * FROM t WHERE id IN (1, 2, 3) AND s NOT IN ('a','b')"),
            "SELECT * FROM t WHERE id IN (?) AND s NOT IN (?)"
        );
        assert_eq!(
            fingerprint("DELETE FROM t WHERE id in (1)").map(|f| f.loose),
            fingerprint("DELETE FROM t WHERE id in(7,8,9,10)").map(|f| f.loose)
        );
        // Only IN lists: a function's arguments stay as they are.
        assert_eq!(
            loose_text("SELECT coalesce(1, 2), min(3) FROM t"),
            "SELECT coalesce(?, ?), min(?) FROM t"
        );
        // A word that ends in "in" is not IN.
        assert_eq!(loose_text("SELECT fin(1, 2)"), "SELECT fin(?, ?)");
        // A list with something else in it stays.
        assert_eq!(loose_text("WHERE a IN (1, b)"), "WHERE a IN (?, b)");
    }

    #[test]
    fn fingerprints_are_sha256_hex() {
        let f = fingerprint("SELECT 1").unwrap();
        assert_eq!(f.exact.len(), 64);
        assert_eq!(f.exact, hash("SELECT 1"));
        assert_eq!(f.loose, hash("SELECT ?"));
        // Case is kept: identifiers may be case sensitive.
        assert_ne!(
            fingerprint("select * from T"),
            fingerprint("SELECT * FROM T")
        );
    }
}
