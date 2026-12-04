//! The console: Faiss has no query language, so a command is one of
//! Faiss's own methods, the index's name and a JSON body:
//!
//! ```text
//! # a comment
//! search docs {"vector": [0.1, 0.2, 0.3], "k": 5}
//!
//! add docs
//! {"ids": [7], "vectors": [[0.1, 0.2, 0.3]], "fields": [{"title": "a"}]}
//! ```
//!
//! A command starts at a line whose first word is a command and ends at a
//! blank line (once the body's braces are balanced) or at the next command.
//! Whole lines starting with `#` or `//` are comments.

use dbine_driver::{ScriptStatement, StatementKind};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    List,
    Info,
    Search,
    RangeSearch,
    Reconstruct,
    ReconstructN,
    Add,
    Update,
    RemoveIds,
    DropField,
    Train,
    Create,
    Set,
    Rename,
    Drop,
    Backup,
    Restore,
    DeleteBackup,
}

pub const VERBS: &[(&str, Verb)] = &[
    ("list", Verb::List),
    ("info", Verb::Info),
    ("search", Verb::Search),
    ("range_search", Verb::RangeSearch),
    ("reconstruct", Verb::Reconstruct),
    ("reconstruct_n", Verb::ReconstructN),
    ("add", Verb::Add),
    ("add_with_ids", Verb::Add),
    ("update", Verb::Update),
    ("remove_ids", Verb::RemoveIds),
    ("drop_field", Verb::DropField),
    ("train", Verb::Train),
    ("create", Verb::Create),
    ("set", Verb::Set),
    ("rename", Verb::Rename),
    ("drop", Verb::Drop),
    ("backup", Verb::Backup),
    ("restore", Verb::Restore),
    ("delete_backup", Verb::DeleteBackup),
];

impl Verb {
    pub fn name(self) -> &'static str {
        VERBS
            .iter()
            .find(|(_, v)| *v == self)
            .map(|(n, _)| *n)
            .unwrap_or("?")
    }

    /// Reads only (a read-only connection's allowlist).
    pub fn reads(self) -> bool {
        matches!(
            self,
            Verb::List
                | Verb::Info
                | Verb::Search
                | Verb::RangeSearch
                | Verb::Reconstruct
                | Verb::ReconstructN
        )
    }

    /// Needs an index's name.
    pub fn needs_index(self) -> bool {
        !matches!(
            self,
            Verb::List | Verb::Backup | Verb::Restore | Verb::DeleteBackup
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub verb: Verb,
    pub index: Option<String>,
    pub body: Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Located {
    pub command: Command,
    pub offset: usize,
    pub line: u32,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParseError {
    pub message: String,
    pub offset: usize,
    pub line: u32,
    pub end: usize,
}

fn first_word(line: &str) -> &str {
    let t = line.trim_start();
    let end = t
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(t.len());
    &t[..end]
}

fn verb_of(line: &str) -> Option<Verb> {
    let w = first_word(line);
    let rest = &line.trim_start()[w.len()..];
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('{')) {
        return None;
    }
    VERBS
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(w))
        .map(|(_, v)| *v)
}

fn is_comment(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with('#') || t.starts_with("//")
}

/// Net `{`/`[` depth, ignoring those inside JSON strings.
fn depth(text: &str) -> i64 {
    let (mut d, mut in_str, mut esc) = (0i64, false, false);
    for c in text.chars() {
        if in_str {
            match (esc, c) {
                (true, _) => esc = false,
                (false, '\\') => esc = true,
                (false, '"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' | '[' => d += 1,
            '}' | ']' => d -= 1,
            _ => {}
        }
    }
    d
}

/// The index name and the rest of a command's first line: a bare name up
/// to a blank or `{`, or a name in double quotes.
fn split_head(rest: &str) -> Result<(Option<String>, &str), ()> {
    let r = rest.trim_start();
    if r.is_empty() || r.starts_with('{') {
        return Ok((None, r));
    }
    if let Some(q) = r.strip_prefix('"') {
        let end = q.find('"').ok_or(())?;
        return Ok((Some(q[..end].to_string()), &q[end + 1..]));
    }
    let end = r
        .find(|c: char| c.is_whitespace() || c == '{')
        .unwrap_or(r.len());
    Ok((Some(r[..end].to_string()), &r[end..]))
}

struct Open {
    verb: Verb,
    head: String,
    body: Vec<String>,
    offset: usize,
    line: u32,
    end: usize,
}

fn finish(o: Open, out: &mut Vec<Result<Located, ParseError>>) {
    let fail = |message: String| ParseError {
        message,
        offset: o.offset,
        line: o.line,
        end: o.end,
    };
    let parsed = (|| -> Result<Command, String> {
        let (index, first) = split_head(&o.head).map_err(|()| {
            format!(
                "Línea {}: falta la comilla que cierra el nombre del índice.",
                o.line
            )
        })?;
        let mut text = first.to_string();
        for b in &o.body {
            text.push('\n');
            text.push_str(b);
        }
        let text = text.trim();
        let body = if text.is_empty() {
            Value::Object(Default::default())
        } else {
            serde_json::from_str::<Value>(text).map_err(|e| {
                format!(
                    "Línea {}: el cuerpo de {} no es JSON válido ({e}).",
                    o.line,
                    o.verb.name()
                )
            })?
        };
        if !body.is_object() {
            return Err(format!(
                "Línea {}: el cuerpo de {} tiene que ser un objeto JSON, entre llaves.",
                o.line,
                o.verb.name()
            ));
        }
        if o.verb.needs_index() && index.is_none() {
            return Err(format!(
                "Línea {}: falta el nombre del índice después de {}.",
                o.line,
                o.verb.name()
            ));
        }
        Ok(Command {
            verb: o.verb,
            index,
            body,
        })
    })();
    out.push(match parsed {
        Ok(command) => Ok(Located {
            command,
            offset: o.offset,
            line: o.line,
            end: o.end,
        }),
        Err(m) => Err(fail(m)),
    });
}

fn scan(text: &str) -> Vec<Result<Located, ParseError>> {
    let mut out = Vec::new();
    let mut cur: Option<Open> = None;
    let mut bad: Option<ParseError> = None;
    let mut pos = 0usize;
    for (n, raw) in text.split_inclusive('\n').enumerate() {
        let start = pos;
        pos += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let lead = start + (line.len() - line.trim_start().len());
        let end = start + line.trim_end().len();
        let no = n as u32 + 1;
        if is_comment(line) {
            continue;
        }
        let blank = line.trim().is_empty();
        if let Some(o) = &mut cur {
            let open = depth(&o.head) + o.body.iter().map(|b| depth(b)).sum::<i64>() > 0;
            if open && verb_of(line).is_none() {
                o.body.push(line.to_string());
                if !blank {
                    o.end = end;
                }
                continue;
            }
        }
        if blank {
            if let Some(o) = cur.take() {
                finish(o, &mut out);
            }
            if let Some(b) = bad.take() {
                out.push(Err(b));
            }
            continue;
        }
        if let Some(verb) = verb_of(line) {
            if let Some(o) = cur.take() {
                finish(o, &mut out);
            }
            if let Some(b) = bad.take() {
                out.push(Err(b));
            }
            let w = first_word(line);
            cur = Some(Open {
                verb,
                head: line.trim_start()[w.len()..].to_string(),
                body: Vec::new(),
                offset: lead,
                line: no,
                end,
            });
            continue;
        }
        if let Some(o) = &mut cur {
            o.body.push(line.to_string());
            o.end = end;
            continue;
        }
        match &mut bad {
            Some(b) => b.end = end,
            None => {
                bad = Some(ParseError {
                    message: format!(
                        "Línea {no}: «{}» no es un comando de Faiss.\nLos comandos son list, info, search, range_search, reconstruct, reconstruct_n, add, update, remove_ids, drop_field, train, create, set, rename, drop, backup, restore y delete_backup.",
                        first_word(line).chars().take(40).collect::<String>()
                    ),
                    offset: lead,
                    line: no,
                    end,
                })
            }
        }
    }
    if let Some(o) = cur.take() {
        finish(o, &mut out);
    }
    if let Some(b) = bad.take() {
        out.push(Err(b));
    }
    out.sort_by_key(|r| match r {
        Ok(l) => l.offset,
        Err(e) => e.offset,
    });
    out
}

/// What a run of `text` changes, for the editor's confirmation on a
/// production connection: each command a read-only connection refuses
/// ([`Verb::reads`]). `None` when the script doesn't parse.
pub fn changes(text: &str) -> Option<Vec<dbine_driver::Change>> {
    let cmds = parse(text).ok()?;
    Some(
        cmds.iter()
            .filter(|c| !c.command.verb.reads())
            .map(|c| dbine_driver::Change {
                keyword: c.command.verb.name().to_string(),
                start: c.offset,
                end: c.end,
                line: c.line,
            })
            .collect(),
    )
}

/// The commands of a script, or the first line that isn't one.
pub fn parse(text: &str) -> Result<Vec<Located>, ParseError> {
    scan(text).into_iter().collect()
}

/// The script cut into commands, as `execute` runs and numbers them; a line
/// that isn't a command is still a unit (running it reports the error).
pub fn split(text: &str) -> Vec<ScriptStatement> {
    scan(text)
        .into_iter()
        .map(|r| {
            let (start, end, line) = match r {
                Ok(l) => (l.offset, l.end, l.line),
                Err(e) => (e.offset, e.end, e.line),
            };
            ScriptStatement {
                text: text[start..end].to_string(),
                start,
                end,
                line,
                kind: StatementKind::Sql,
                repeat: 1,
                error: None,
            }
        })
        .collect()
}

/// A name as the console takes it: bare, or in double quotes when it has
/// blanks, braces or quotes.
pub fn quote(name: &str) -> String {
    if name.is_empty()
        || name
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '{' | '}' | '"' | '#'))
        || name.starts_with("//")
    {
        format!("\"{}\"", name.replace('"', ""))
    } else {
        name.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change_lines(c: Option<Vec<dbine_driver::Change>>) -> Vec<u32> {
        c.expect("parses").iter().map(|x| x.line).collect()
    }

    #[test]
    fn production_changes_follow_the_read_only_check() {
        let s = "list\ninfo docs\nsearch docs {\"vector\": [1, 2], \"k\": 3}\nadd docs {\"vectors\": [[1, 2]]}\nreconstruct docs {\"id\": 1}\nremove_ids docs {\"ids\": [1]}";
        assert_eq!(change_lines(changes(s)), [4, 6]);
        assert_eq!(change_lines(changes("list\ninfo docs")), Vec::<u32>::new());
        assert!(changes("buscar docs {}").is_none());
    }

    #[test]
    fn commands_with_bodies_on_one_or_many_lines() {
        let s = "# a\nsearch docs {\"vector\": [1, 2], \"k\": 3}\nadd \"mi índice\"\n{\n  \"vectors\": [[1, 2]]\n}\n\nlist\ninfo docs\n";
        let cmds = parse(s).unwrap();
        assert_eq!(cmds.len(), 4);
        assert_eq!(cmds[0].command.verb, Verb::Search);
        assert_eq!(cmds[0].command.index.as_deref(), Some("docs"));
        assert_eq!(cmds[0].command.body["k"], 3);
        assert_eq!(cmds[0].line, 2);
        assert_eq!(cmds[1].command.index.as_deref(), Some("mi índice"));
        assert_eq!(cmds[1].command.body["vectors"][0][1], 2);
        assert_eq!(cmds[2].command.verb, Verb::List);
        assert_eq!(cmds[3].command.verb, Verb::Info);
        let units = split(s);
        assert_eq!(units.len(), 4);
        assert_eq!(
            units[1].text,
            "add \"mi índice\"\n{\n  \"vectors\": [[1, 2]]\n}"
        );
    }

    #[test]
    fn what_is_not_a_command_is_placed() {
        let e = parse("search docs {}\n\nbuscar docs {}\n").unwrap_err();
        assert_eq!(e.line, 3);
        assert!(e.message.contains("buscar"), "{}", e.message);
        let e = parse("search docs {\"k\": }").unwrap_err();
        assert!(e.message.contains("JSON"), "{}", e.message);
        let e = parse("search {\"k\": 1}").unwrap_err();
        assert!(e.message.contains("falta el nombre"), "{}", e.message);
        assert_eq!(split("search docs {}\n\nbuscar\n").len(), 2);
    }

    #[test]
    fn names_are_quoted_when_they_need_it() {
        assert_eq!(quote("docs"), "docs");
        assert_eq!(quote("mis docs"), "\"mis docs\"");
    }
}
