//! Ahnlich's command language (`ahnlich-cli`'s), for the DB and its AI
//! proxy: one command per line or between `;`, one that opens a
//! parenthesis, a bracket or a brace going on until it closes them;
//! `"…"` values with backslash escapes; a line starting with `#` is a
//! comment. A command always names what it reads (`GETSIMN` takes how
//! many, `LISTSTOREENTRIES` returns 100 without `LIMIT`): the rules are
//! about what empties or drops a store.

use super::Finding;

struct Tok<'a> {
    text: &'a str,
    start: usize,
    end: usize,
    quoted: bool,
}

impl Tok<'_> {
    fn p(&self, c: u8) -> bool {
        !self.quoted && self.text.len() == 1 && self.text.as_bytes()[0] == c
    }

    fn is(&self, w: &str) -> bool {
        !self.quoted && self.text.eq_ignore_ascii_case(w)
    }

    /// A quoted value without its quotes (escapes left as written).
    fn value(&self) -> &str {
        if self.quoted {
            let inner = &self.text[1..];
            inner.strip_suffix('"').unwrap_or(inner)
        } else {
            self.text
        }
    }
}

const PUNCT: &[u8] = b"()[]{},=!:;\"";

/// The tokens of each statement.
fn statements(script: &str) -> Vec<Vec<Tok<'_>>> {
    let b = script.as_bytes();
    let mut out = Vec::new();
    let mut cur: Vec<Tok> = Vec::new();
    let mut depth = 0u32;
    let mut line_start = true;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if (c == b'\n' || c == b';') && depth == 0 {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
            line_start = c == b'\n';
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            line_start |= c == b'\n';
            i += 1;
            continue;
        }
        if c == b'#' && line_start && cur.is_empty() {
            i = script[i..].find('\n').map_or(b.len(), |p| i + p);
            continue;
        }
        line_start = false;
        let start = i;
        let quoted = c == b'"';
        if quoted {
            i += 1;
            while i < b.len() && b[i] != b'"' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
        } else if PUNCT.contains(&c) {
            match c {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            i += 1;
        } else {
            while i < b.len() && !b[i].is_ascii_whitespace() && !PUNCT.contains(&b[i]) {
                i += 1;
            }
        }
        // An escape at the very end can step past it.
        let end = i.min(b.len());
        cur.push(Tok {
            text: &script[start..end],
            start,
            end,
            quoted,
        });
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Runs of blanks as one space.
fn collapsed(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The index of the bracket closing the one at `open`.
fn closing(t: &[Tok], open: usize) -> usize {
    let mut d = 0;
    for (k, x) in t.iter().enumerate().skip(open) {
        if x.p(b'(') || x.p(b'[') || x.p(b'{') {
            d += 1;
        } else if x.p(b')') || x.p(b']') || x.p(b'}') {
            d -= 1;
            if d == 0 {
                return k;
            }
        }
    }
    t.len()
}

/// A raw value up to the next `,`, `)`, `]` or `}`, as the CLI reads it;
/// the index after it.
fn value(script: &str, t: &[Tok], at: usize) -> (String, usize) {
    let mut k = at;
    while k < t.len() && !(t[k].p(b',') || t[k].p(b')') || t[k].p(b']') || t[k].p(b'}')) {
        k += 1;
    }
    let v = match &t[at..k] {
        [one] => one.value().to_string(),
        [] => String::new(),
        many => script[many[0].start..many[many.len() - 1].end]
            .trim()
            .to_string(),
    };
    (v, k)
}

/// The comparisons of a condition: (key, whether it's = / IN, its values).
fn comparisons(script: &str, t: &[Tok]) -> Vec<(String, bool, Vec<String>)> {
    let mut out = Vec::new();
    let mut k = 0;
    while k + 1 < t.len() {
        let key = t[k].value().to_string();
        let (positive, from) = if t[k + 1].p(b'=') {
            (true, k + 2)
        } else if t[k + 1].p(b'!') && t.get(k + 2).is_some_and(|x| x.p(b'=')) {
            (false, k + 3)
        } else if t[k + 1].is("in") && t.get(k + 2).is_some_and(|x| x.p(b'(')) {
            (true, k + 2)
        } else if t[k + 1].is("not")
            && t.get(k + 2).is_some_and(|x| x.is("in"))
            && t.get(k + 3).is_some_and(|x| x.p(b'('))
        {
            (false, k + 3)
        } else {
            k += 1;
            continue;
        };
        let mut values = Vec::new();
        if t.get(from).is_some_and(|x| x.p(b'(')) {
            let close = closing(t, from);
            let mut j = from + 1;
            while j < close {
                let (v, next) = value(script, &t[..close], j);
                values.push(v);
                j = next + 1;
            }
            k = close;
        } else {
            let (v, next) = value(script, t, from);
            values.push(v);
            k = next;
        }
        values.sort();
        values.dedup();
        out.push((key, positive, values));
    }
    out
}

/// A condition that holds for every entry: only `OR`s, with a comparison
/// and its opposite on the same key (`(a = x) OR (a != x)`, `IN (x, y)`
/// and `NOT IN (y, x)`).
fn always_true(script: &str, cond: &[Tok]) -> bool {
    if cond.iter().any(|x| x.is("and")) {
        return false;
    }
    let cs = comparisons(script, cond);
    cs.iter()
        .any(|a| cs.iter().any(|b| a.0 == b.0 && a.1 && !b.1 && a.2 == b.2))
}

pub(super) fn lint(script: &str, out: &mut Vec<Finding>) {
    for st in statements(script) {
        let first = &st[0];
        let end = st[st.len() - 1].end;
        let call = || collapsed(&script[first.start..end]);
        let rule = if first.is("clearstore") || first.is("purgestores") {
            "write-all"
        } else if first.is("dropstore") || first.is("dropschema") {
            "drop-collection"
        } else if first.is("delpred") && st.get(1).is_some_and(|x| x.p(b'(')) {
            let close = closing(&st, 1);
            if close >= st.len() || !always_true(script, &st[1..=close]) {
                continue;
            }
            let rest = st
                .get(close + 1)
                .map_or(String::new(), |x| collapsed(&script[x.start..end]));
            out.push(
                Finding::new("write-all", first.start, end)
                    .param("call", format!("{} (…) {rest}", first.text)),
            );
            continue;
        } else {
            continue;
        };
        out.push(Finding::new(rule, first.start, end).param("call", call()));
    }
}
