//! A small GraphQL reader: enough of the syntax to tell what an operation
//! is (a query or a mutation), find a collection's field and its arguments
//! in a `Get`, and know the order of the fields a query asked for (Weaviate
//! answers an object's fields sorted by name, not in the order asked).
//!
//! Positions are byte offsets in the text read.

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    /// `{ } ( ) [ ] : = @ ! | &`
    Punct(char),
    /// `...`
    Spread,
    Name(String),
    /// A string's value, escapes read.
    Str(String),
    Num(String),
    /// `$name`
    Var(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GqlError {
    pub message: String,
    pub offset: usize,
}

fn err<T>(message: impl Into<String>, offset: usize) -> Result<T, GqlError> {
    Err(GqlError {
        message: message.into(),
        offset,
    })
}

fn name_start(c: char) -> bool {
    c == '_' || c.is_ascii_alphabetic()
}

fn name_char(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

/// The tokens of `text`: whitespace, commas and `#` comments skipped.
pub fn lex(text: &str) -> Result<Vec<Token>, GqlError> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = text[i..].chars().next().unwrap_or(' ');
        let start = i;
        if c.is_whitespace() || c == ',' || c == '\u{feff}' {
            i += c.len_utf8();
            continue;
        }
        if c == '#' {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if text[i..].starts_with("...") {
            out.push(Token {
                tok: Tok::Spread,
                start,
                end: i + 3,
            });
            i += 3;
            continue;
        }
        if "{}()[]:=@!|&".contains(c) {
            out.push(Token {
                tok: Tok::Punct(c),
                start,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        if c == '$' || name_start(c) {
            let from = if c == '$' { i + 1 } else { i };
            let mut j = from;
            while j < b.len() && name_char(b[j] as char) {
                j += 1;
            }
            if j == from {
                return err("falta el nombre de la variable después de $", start);
            }
            let name = text[from..j].to_string();
            out.push(Token {
                tok: if c == '$' {
                    Tok::Var(name)
                } else {
                    Tok::Name(name)
                },
                start,
                end: j,
            });
            i = j;
            continue;
        }
        if c == '-' || c.is_ascii_digit() {
            let mut j = i + 1;
            while j < b.len()
                && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'.' | b'+' | b'-'))
            {
                j += 1;
            }
            out.push(Token {
                tok: Tok::Num(text[i..j].to_string()),
                start,
                end: j,
            });
            i = j;
            continue;
        }
        if text[i..].starts_with("\"\"\"") {
            let mut j = i + 3;
            let mut value = String::new();
            loop {
                if j >= b.len() {
                    return err("falta cerrar el texto de bloque (\"\"\")", start);
                }
                if text[j..].starts_with("\\\"\"\"") {
                    value.push_str("\"\"\"");
                    j += 4;
                } else if text[j..].starts_with("\"\"\"") {
                    j += 3;
                    break;
                } else {
                    let ch = text[j..].chars().next().unwrap_or(' ');
                    value.push(ch);
                    j += ch.len_utf8();
                }
            }
            out.push(Token {
                tok: Tok::Str(value),
                start,
                end: j,
            });
            i = j;
            continue;
        }
        if c == '"' {
            let mut j = i + 1;
            let mut value = String::new();
            loop {
                let Some(ch) = text[j..].chars().next() else {
                    return err("falta cerrar las comillas", start);
                };
                if ch == '\n' {
                    return err("falta cerrar las comillas", start);
                }
                j += ch.len_utf8();
                match ch {
                    '"' => break,
                    '\\' => {
                        let Some(e) = text[j..].chars().next() else {
                            return err("falta cerrar las comillas", start);
                        };
                        j += e.len_utf8();
                        match e {
                            'n' => value.push('\n'),
                            't' => value.push('\t'),
                            'r' => value.push('\r'),
                            'b' => value.push('\u{8}'),
                            'f' => value.push('\u{c}'),
                            'u' => {
                                let hex = text.get(j..j + 4).unwrap_or_default();
                                let Some(u) =
                                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                                else {
                                    return err("escape \\u no válido", j - 2);
                                };
                                value.push(u);
                                j += 4;
                            }
                            other => value.push(other),
                        }
                    }
                    other => value.push(other),
                }
            }
            out.push(Token {
                tok: Tok::Str(value),
                start,
                end: j,
            });
            i = j;
            continue;
        }
        return err(format!("carácter inesperado «{c}»"), start);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Query,
    Mutation,
    Subscription,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DefKind {
    Operation(OpKind),
    Fragment { name: String, on: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Definition {
    pub kind: DefKind,
    pub selection: Vec<Selection>,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Selection {
    Field(Field),
    Inline {
        on: Option<String>,
        selection: Vec<Selection>,
    },
    Spread(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub alias: Option<String>,
    pub name: String,
    pub start: usize,
    /// Where the field's name ends: arguments go right after it.
    pub name_end: usize,
    pub args: Option<Args>,
    pub selection: Option<Vec<Selection>>,
    pub end: usize,
}

impl Field {
    /// The key the answer gives it: its alias, else its name.
    pub fn key(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.name)
    }

    /// Its own fields (inline fragments' fields too), in order.
    pub fn fields(&self) -> Vec<&Field> {
        self.selection.as_deref().map(fields_of).unwrap_or_default()
    }

    pub fn arg(&self, name: &str) -> Option<&Arg> {
        self.args.as_ref()?.items.iter().find(|a| a.name == name)
    }
}

/// The fields of a selection, those of inline fragments in their place.
pub fn fields_of(selection: &[Selection]) -> Vec<&Field> {
    let mut out = Vec::new();
    for s in selection {
        match s {
            Selection::Field(f) => out.push(f),
            Selection::Inline { selection, .. } => out.extend(fields_of(selection)),
            Selection::Spread(_) => {}
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    /// The `(` and the `)`.
    pub open: usize,
    pub close: usize,
    pub items: Vec<Arg>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Arg {
    pub name: String,
    pub start: usize,
    pub value_start: usize,
    pub value_end: usize,
}

struct Parser<'a> {
    t: &'a [Token],
    i: usize,
    len: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i).map(|t| &t.tok)
    }

    fn at(&self) -> usize {
        self.t.get(self.i).map_or(self.len, |t| t.start)
    }

    fn last_end(&self) -> usize {
        self.i
            .checked_sub(1)
            .and_then(|i| self.t.get(i))
            .map_or(0, |t| t.end)
    }

    fn is_punct(&self, c: char) -> bool {
        self.peek() == Some(&Tok::Punct(c))
    }

    fn expect(&mut self, c: char) -> Result<usize, GqlError> {
        if self.is_punct(c) {
            self.i += 1;
            Ok(self.last_end())
        } else {
            err(format!("se esperaba «{c}»"), self.at())
        }
    }

    fn name(&mut self) -> Result<String, GqlError> {
        match self.peek() {
            Some(Tok::Name(n)) => {
                let n = n.clone();
                self.i += 1;
                Ok(n)
            }
            _ => err("se esperaba un nombre", self.at()),
        }
    }

    /// Skips one value: a variable, scalar, list or object.
    fn value(&mut self) -> Result<(), GqlError> {
        match self.peek() {
            Some(Tok::Var(_) | Tok::Num(_) | Tok::Str(_) | Tok::Name(_)) => {
                self.i += 1;
                Ok(())
            }
            Some(Tok::Punct('[')) => {
                self.i += 1;
                while !self.is_punct(']') {
                    if self.peek().is_none() {
                        return err("falta cerrar «[»", self.at());
                    }
                    self.value()?;
                }
                self.i += 1;
                Ok(())
            }
            Some(Tok::Punct('{')) => {
                self.i += 1;
                while !self.is_punct('}') {
                    if self.peek().is_none() {
                        return err("falta cerrar «{»", self.at());
                    }
                    self.name()?;
                    self.expect(':')?;
                    self.value()?;
                }
                self.i += 1;
                Ok(())
            }
            _ => err("se esperaba un valor", self.at()),
        }
    }

    fn args(&mut self) -> Result<Option<Args>, GqlError> {
        if !self.is_punct('(') {
            return Ok(None);
        }
        let open = self.at();
        self.i += 1;
        let mut items = Vec::new();
        while !self.is_punct(')') {
            if self.peek().is_none() {
                return err("falta cerrar «(»", open);
            }
            let start = self.at();
            let name = self.name()?;
            self.expect(':')?;
            let value_start = self.at();
            self.value()?;
            items.push(Arg {
                name,
                start,
                value_start,
                value_end: self.last_end(),
            });
        }
        let close = self.at();
        self.i += 1;
        Ok(Some(Args { open, close, items }))
    }

    fn directives(&mut self) -> Result<(), GqlError> {
        while self.is_punct('@') {
            self.i += 1;
            self.name()?;
            self.args()?;
        }
        Ok(())
    }

    /// `( $v: Type = default … )` after an operation's name.
    fn variable_definitions(&mut self) -> Result<(), GqlError> {
        if !self.is_punct('(') {
            return Ok(());
        }
        let open = self.at();
        let mut depth = 0;
        loop {
            match self.peek() {
                None => return err("falta cerrar «(»", open),
                Some(Tok::Punct('(')) => depth += 1,
                Some(Tok::Punct(')')) => {
                    depth -= 1;
                    if depth == 0 {
                        self.i += 1;
                        return Ok(());
                    }
                }
                _ => {}
            }
            self.i += 1;
        }
    }

    fn selection_set(&mut self) -> Result<Vec<Selection>, GqlError> {
        let open = self.at();
        self.expect('{')?;
        let mut out = Vec::new();
        while !self.is_punct('}') {
            if self.peek().is_none() {
                return err("falta cerrar «{»", open);
            }
            if self.peek() == Some(&Tok::Spread) {
                self.i += 1;
                match self.peek() {
                    Some(Tok::Name(n)) if n == "on" => {
                        self.i += 1;
                        let on = self.name()?;
                        self.directives()?;
                        let selection = self.selection_set()?;
                        out.push(Selection::Inline {
                            on: Some(on),
                            selection,
                        });
                    }
                    Some(Tok::Name(_)) => {
                        let n = self.name()?;
                        self.directives()?;
                        out.push(Selection::Spread(n));
                    }
                    _ => {
                        self.directives()?;
                        let selection = self.selection_set()?;
                        out.push(Selection::Inline {
                            on: None,
                            selection,
                        });
                    }
                }
                continue;
            }
            out.push(Selection::Field(self.field()?));
        }
        self.i += 1;
        Ok(out)
    }

    fn field(&mut self) -> Result<Field, GqlError> {
        let start = self.at();
        let first = self.name()?;
        let (alias, name) = if self.is_punct(':') {
            self.i += 1;
            (Some(first), self.name()?)
        } else {
            (None, first)
        };
        let name_end = self.last_end();
        let args = self.args()?;
        self.directives()?;
        let selection = if self.is_punct('{') {
            Some(self.selection_set()?)
        } else {
            None
        };
        Ok(Field {
            alias,
            name,
            start,
            name_end,
            args,
            selection,
            end: self.last_end(),
        })
    }

    fn definition(&mut self) -> Result<Definition, GqlError> {
        let start = self.at();
        if self.is_punct('{') {
            let selection = self.selection_set()?;
            return Ok(Definition {
                kind: DefKind::Operation(OpKind::Query),
                selection,
                start,
                end: self.last_end(),
            });
        }
        let word = self.name()?;
        let kind = match word.as_str() {
            "query" => DefKind::Operation(OpKind::Query),
            "mutation" => DefKind::Operation(OpKind::Mutation),
            "subscription" => DefKind::Operation(OpKind::Subscription),
            "fragment" => {
                let name = self.name()?;
                match self.peek() {
                    Some(Tok::Name(n)) if n == "on" => self.i += 1,
                    _ => return err("se esperaba «on»", self.at()),
                }
                let on = self.name()?;
                DefKind::Fragment { name, on }
            }
            other => {
                return err(
                    format!("se esperaba query, mutation, fragment o «{{», no «{other}»"),
                    start,
                )
            }
        };
        if matches!(kind, DefKind::Operation(_)) {
            if matches!(self.peek(), Some(Tok::Name(_))) {
                self.i += 1;
            }
            self.variable_definitions()?;
        }
        self.directives()?;
        let selection = self.selection_set()?;
        Ok(Definition {
            kind,
            selection,
            start,
            end: self.last_end(),
        })
    }
}

/// The definitions of a GraphQL document.
pub fn parse(text: &str) -> Result<Vec<Definition>, GqlError> {
    let tokens = lex(text)?;
    let mut p = Parser {
        t: &tokens,
        i: 0,
        len: text.len(),
    };
    let mut out = Vec::new();
    while p.peek().is_some() {
        out.push(p.definition()?);
    }
    if out.is_empty() {
        return err("la consulta GraphQL está vacía", 0);
    }
    Ok(out)
}

/// The operations of a document (fragments left out).
pub fn operations(defs: &[Definition]) -> impl Iterator<Item = (OpKind, &Definition)> {
    defs.iter().filter_map(|d| match d.kind {
        DefKind::Operation(k) => Some((k, d)),
        DefKind::Fragment { .. } => None,
    })
}

/// The first operation's top-level field `name` (`Get`, `Aggregate`…).
pub fn top_field<'a>(defs: &'a [Definition], name: &str) -> Option<&'a Field> {
    operations(defs)
        .next()
        .and_then(|(_, d)| fields_of(&d.selection).into_iter().find(|f| f.name == name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_skip_comments_and_commas() {
        let t =
            lex("{ Get, # a comment { }\n X(limit: -5, where: \"a\\\"b\") { ... on Y { $v } } }")
                .unwrap();
        let toks: Vec<Tok> = t.into_iter().map(|t| t.tok).collect();
        assert_eq!(
            toks,
            vec![
                Tok::Punct('{'),
                Tok::Name("Get".into()),
                Tok::Name("X".into()),
                Tok::Punct('('),
                Tok::Name("limit".into()),
                Tok::Punct(':'),
                Tok::Num("-5".into()),
                Tok::Name("where".into()),
                Tok::Punct(':'),
                Tok::Str("a\"b".into()),
                Tok::Punct(')'),
                Tok::Punct('{'),
                Tok::Spread,
                Tok::Name("on".into()),
                Tok::Name("Y".into()),
                Tok::Punct('{'),
                Tok::Var("v".into()),
                Tok::Punct('}'),
                Tok::Punct('}'),
                Tok::Punct('}'),
            ]
        );
        assert_eq!(
            lex(r#""""a "quoted" \""" b""""#).unwrap()[0].tok,
            Tok::Str("a \"quoted\" \"\"\" b".into())
        );
        assert_eq!(lex("\"\\u00e9\"").unwrap()[0].tok, Tok::Str("é".into()));
        assert!(lex("\"open").is_err());
        assert!(lex("{ % }").is_err());
    }

    #[test]
    fn operations_and_their_kinds() {
        let defs =
            parse("query Q($x: Int = 3) @dir { a } mutation { b(c: 1) } fragment F on T { d }")
                .unwrap();
        let kinds: Vec<OpKind> = operations(&defs).map(|(k, _)| k).collect();
        assert_eq!(kinds, [OpKind::Query, OpKind::Mutation]);
        assert!(
            matches!(&defs[2].kind, DefKind::Fragment { name, on } if name == "F" && on == "T")
        );
        assert_eq!(
            parse("{ a }").unwrap()[0].kind,
            DefKind::Operation(OpKind::Query)
        );
        assert!(parse("").is_err());
        assert!(parse("{ a").is_err());
        assert!(parse("select * from x").is_err());
    }

    #[test]
    fn a_get_with_its_class_its_arguments_and_its_fields_in_order() {
        let text = r#"{
  Get {
    Article(limit: 10, where: {path: ["n"], operator: Equal, valueInt: 1}) {
      title
      n: count
      geo { latitude longitude }
      wrote { __typename ... on Author { _additional { id } } }
      _additional { id distance vectors { text image } }
    }
  }
}"#;
        let defs = parse(text).unwrap();
        let get = top_field(&defs, "Get").unwrap();
        let classes = get.fields();
        assert_eq!(classes.len(), 1);
        let c = classes[0];
        assert_eq!(c.name, "Article");
        assert_eq!(&text[c.start..c.name_end], "Article");
        let args = c.args.as_ref().unwrap();
        assert_eq!(&text[args.open..=args.open], "(");
        assert_eq!(&text[args.close..=args.close], ")");
        let names: Vec<&str> = args.items.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["limit", "where"]);
        let w = c.arg("where").unwrap();
        assert_eq!(
            &text[w.value_start..w.value_end],
            r#"{path: ["n"], operator: Equal, valueInt: 1}"#
        );
        let keys: Vec<&str> = c.fields().iter().map(|f| f.key()).collect();
        assert_eq!(keys, ["title", "n", "geo", "wrote", "_additional"]);
        let additional = c.fields()[4];
        let sub: Vec<&str> = additional.fields().iter().map(|f| f.key()).collect();
        assert_eq!(sub, ["id", "distance", "vectors"]);
        let vectors: Vec<&str> = additional.fields()[2]
            .fields()
            .iter()
            .map(|f| f.key())
            .collect();
        assert_eq!(vectors, ["text", "image"]);
        // Inline fragments' fields count as the field's own.
        let wrote: Vec<&str> = c.fields()[3].fields().iter().map(|f| f.key()).collect();
        assert_eq!(wrote, ["__typename", "_additional"]);
        // A class without arguments: they'd go right after its name.
        let defs = parse("{ Get { B { x } } }").unwrap();
        let b = top_field(&defs, "Get").unwrap().fields()[0];
        assert!(b.args.is_none());
        assert_eq!(b.name_end, "{ Get { B".len());
    }
}
