//! Which Weaviate reads may run without asking (docs/mcp.md, "Reads"):
//! one `SEARCH` (gRPC's `Search`, the search API Weaviate keeps now that
//! its GraphQL is deprecated) or one GraphQL query. The server can't write
//! through either: the driver's `run_read_only` sends a `SEARCH` to the
//! `Search` RPC and a GraphQL query to `/v1/graphql`, and nowhere else;
//! `Search` has no way to write, and Weaviate's GraphQL schema has no
//! mutation or subscription type (their live tests pin that). But some
//! fields make Weaviate call a model module (`nearText`, `nearImage`…,
//! `ask`, `hybrid`'s vectorized query, `generate`, `rerank`, `summary`…),
//! which bills the user's AI provider account. So, as for SQL and Cypher,
//! an allowlist.
//!
//! - **`SEARCH`**: the keyword and one JSON object (Weaviate's
//!   `SearchRequest` as proto3 JSON), nothing around them; every key of the
//!   object one of [`SEARCH_FREE`], by its `.proto` name or its JSON name
//!   (`near_vector`, `nearVector`), each once. Their messages hold no model
//!   call (the driver's unit test walks the protocol's descriptors), and the
//!   driver reads the request with the protocol's own JSON reader, which
//!   refuses a name it doesn't know; it checks the fields again on the
//!   message it sends.
//! - **GraphQL**: one query (`{ … }` or `query [Name] { … }`) of `Get`,
//!   `Aggregate` or `Explore`; every argument one of [`ARGUMENTS`], each key
//!   of its input object one its [`Shape`] lists; every field of an
//!   `_additional` one of [`ADDITIONAL`].
//!
//! Anything else (a name not listed, a variable, a directive, a fragment,
//! `AGGREGATE`, text this reader can't read the way Weaviate reads it) goes
//! to the user's approval: this check only ever adds approval, so a name it
//! doesn't know asks.
//!
//! The GraphQL lists were checked against Weaviate 1.41's own schema (its
//! introspection, with a collection using `text2vec-openai`,
//! `multi2vec-google`, `generative-openai` and `reranker-cohere`, and one
//! with multi-tenancy) and its source (`Explore`'s arguments, and
//! `consistencyLevel` and `isConsistent`, which appear with replication);
//! the `SEARCH` list against the `SearchRequest` of Weaviate 1.41's
//! `search_get.proto` (the driver's live test compares it with the one the
//! server's version serves).
//!
//! The GraphQL tokens are those of Weaviate's GraphQL library
//! (`tailor-platform/graphql` 0.6): the same whitespace (commas and the
//! BOM included), comments that end at the first control character, the
//! same numbers (`1x` is the number 1 and the name `x`) and strings. A
//! carriage return alone is refused: it ends a GraphQL comment but not a
//! line of the driver's console.

/// The fields of gRPC's `SearchRequest` that read stored data and compute
/// on it, by their `.proto` names: the similarity search over a given
/// vector or a stored object, filters, keyword search (BM25), sorting,
/// groups, pages, the tenant and the consistency level, and which
/// properties and metadata come back. Not here, because they call a model
/// module: `hybrid_search`, `near_text`, `near_image`, `near_audio`,
/// `near_video`, `near_depth`, `near_thermal`, `near_imu`, `generative`,
/// `rerank`; nor `boost`, which nobody reviewed for that.
const SEARCH_FREE: &[&str] = &[
    "collection",
    "tenant",
    "consistency_level",
    "properties",
    "metadata",
    "group_by",
    "limit",
    "offset",
    "autocut",
    "after",
    "sort_by",
    "filters",
    "bm25_search",
    "near_vector",
    "near_object",
    "uses_123_api",
    "uses_125_api",
    "uses_127_api",
];

/// A `.proto` field name as proto3 JSON writes it: each `_` dropped and
/// the character after it in capitals (`uses_123_api` is `uses123Api`).
fn json_name(proto: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in proto.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// The JSON of a text that is one `SEARCH` (CRLF and the blanks around it
/// aside), as the driver's console cuts it.
fn search_body(text: &str) -> Option<String> {
    let t = text.replace("\r\n", "\n");
    let t = t.trim();
    let rest = t
        .get(..6)
        .filter(|k| k.eq_ignore_ascii_case("SEARCH"))
        .map(|_| &t[6..])?;
    if !rest.starts_with(char::is_whitespace) && !rest.starts_with('{') {
        return None;
    }
    Some(rest.trim().to_string())
}

/// The keys of a JSON object, every one as written (repeated ones too).
struct Keys(Vec<String>);

impl<'de> serde::Deserialize<'de> for Keys {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Keys;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Keys, A::Error> {
                let mut keys = Vec::new();
                while let Some(k) = m.next_key::<String>()? {
                    m.next_value::<serde::de::IgnoredAny>()?;
                    keys.push(k);
                }
                Ok(Keys(keys))
            }
        }
        d.deserialize_map(V)
    }
}

/// Whether one `SEARCH` may skip the approval: `Ok` when every key of its
/// request is one of [`SEARCH_FREE`], once.
fn search_free(body: &str) -> Result<(), String> {
    let Keys(keys) =
        serde_json::from_str::<Keys>(body).map_err(|e| format!("not a JSON object: {e}"))?;
    let mut seen: Vec<&str> = Vec::new();
    for k in &keys {
        let field = SEARCH_FREE
            .iter()
            .find(|f| **f == k.as_str() || json_name(f) == *k)
            .ok_or_else(|| format!("field {k}"))?;
        if seen.contains(field) {
            return Err(format!("{k} twice"));
        }
        seen.push(field);
    }
    Ok(())
}

/// Weaviate's root fields that only read.
const ROOT: &[&str] = &["Get", "Aggregate", "Explore"];

/// What an argument's value may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// A number, a string, an enum value or a list of them; never an
    /// object.
    Scalar,
    /// A custom scalar Weaviate reads as data, not as names: a vector, a
    /// vector per target vector, target vectors' weights (their keys are
    /// the collection's vector names).
    Data,
    Where,
    GeoRange,
    GeoCoordinates,
    GeoDistance,
    Sort,
    NearVector,
    NearObject,
    Targets,
    Bm25,
    SearchOperator,
    GroupBy,
    Group,
}

/// The arguments that read stored data and compute on it, of `Get`'s and
/// `Aggregate`'s collections, `Explore` and `topOccurrences`. Not here,
/// because they call a module: `nearText`, `nearImage`, `nearAudio`,
/// `nearVideo`, `nearThermal`, `nearDepth`, `nearIMU`, `ask`, `hybrid`.
const ARGUMENTS: &[(&str, Shape)] = &[
    ("where", Shape::Where),
    ("limit", Shape::Scalar),
    ("offset", Shape::Scalar),
    ("after", Shape::Scalar),
    ("autocut", Shape::Scalar),
    ("objectLimit", Shape::Scalar),
    ("tenant", Shape::Scalar),
    ("consistencyLevel", Shape::Scalar),
    ("sort", Shape::Sort),
    ("nearVector", Shape::NearVector),
    ("nearObject", Shape::NearObject),
    ("bm25", Shape::Bm25),
    // `Get`'s groups (an object) or `Aggregate`'s (a list of properties).
    ("groupBy", Shape::GroupBy),
    ("group", Shape::Group),
];

/// The `_additional` fields that are stored or come from the search
/// itself (`group` is `groupBy`'s groups). Not here, because they call a
/// module: `generate`, `rerank`, `summary`, `spellCheck`, `answer`,
/// `featureProjection`, `nearestNeighbors`, `semanticPath`,
/// `interpretation`, `classification`, `queryProfile`.
const ADDITIONAL: &[&str] = &[
    "id",
    "vector",
    "vectors",
    "distance",
    "certainty",
    "score",
    "explainScore",
    "creationTimeUnix",
    "lastUpdateTimeUnix",
    "isConsistent",
    "group",
];

impl Shape {
    /// The shape of the value under `key` of an object, if the key is one
    /// of this shape's.
    fn key(self, key: &str) -> Option<Shape> {
        let keys: &[(&str, Shape)] = match self {
            Shape::Scalar => return None,
            Shape::Data => return Some(Shape::Data),
            Shape::Where => &[
                ("operator", Shape::Scalar),
                ("operands", Shape::Where),
                ("path", Shape::Scalar),
                ("valueInt", Shape::Scalar),
                ("valueNumber", Shape::Scalar),
                ("valueBoolean", Shape::Scalar),
                ("valueString", Shape::Scalar),
                ("valueText", Shape::Scalar),
                ("valueDate", Shape::Scalar),
                ("valueGeoRange", Shape::GeoRange),
            ],
            Shape::GeoRange => &[
                ("geoCoordinates", Shape::GeoCoordinates),
                ("distance", Shape::GeoDistance),
            ],
            Shape::GeoCoordinates => &[("latitude", Shape::Scalar), ("longitude", Shape::Scalar)],
            Shape::GeoDistance => &[("max", Shape::Scalar)],
            Shape::Sort => &[("path", Shape::Scalar), ("order", Shape::Scalar)],
            Shape::NearVector => &[
                ("vector", Shape::Data),
                ("vectorPerTarget", Shape::Data),
                ("certainty", Shape::Scalar),
                ("distance", Shape::Scalar),
                ("targetVectors", Shape::Scalar),
                ("targets", Shape::Targets),
            ],
            Shape::NearObject => &[
                ("id", Shape::Scalar),
                ("beacon", Shape::Scalar),
                ("certainty", Shape::Scalar),
                ("distance", Shape::Scalar),
                ("targetVectors", Shape::Scalar),
                ("targets", Shape::Targets),
            ],
            Shape::Targets => &[
                ("targetVectors", Shape::Scalar),
                ("combinationMethod", Shape::Scalar),
                ("weights", Shape::Data),
            ],
            Shape::Bm25 => &[
                ("query", Shape::Scalar),
                ("properties", Shape::Scalar),
                ("searchOperator", Shape::SearchOperator),
            ],
            Shape::SearchOperator => &[
                ("operator", Shape::Scalar),
                ("minimumOrTokensMatch", Shape::Scalar),
            ],
            Shape::GroupBy => &[
                ("path", Shape::Scalar),
                ("groups", Shape::Scalar),
                ("objectsPerGroup", Shape::Scalar),
            ],
            Shape::Group => &[("type", Shape::Scalar), ("force", Shape::Scalar)],
        };
        keys.iter().find(|(k, _)| *k == key).map(|(_, s)| *s)
    }
}

/// Deeper than this is refused (and never a stack overflow).
const MAX_DEPTH: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tok<'a> {
    /// `{ } ( ) [ ] :`
    Punct(u8),
    /// `...`
    Spread,
    Name(&'a str),
    /// A number or a string: a value without names in it.
    Scalar,
}

/// The tokens of `text` as Weaviate's GraphQL library reads them; `Err`
/// for anything it would refuse, and for what this check doesn't take
/// (variables, directives, a carriage return alone).
fn tokens(text: &str) -> Result<Vec<Tok<'_>>, String> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b',' => i += 1,
            b'\r' if b.get(i + 1) == Some(&b'\n') => i += 2,
            b'\r' => return Err("a carriage return alone".into()),
            // To the first character below U+0020 other than a tab.
            b'#' => {
                i += 1;
                while i < b.len() && (b[i] == b'\t' || b[i] >= 0x20) {
                    i += 1;
                }
            }
            b'.' if b[i..].starts_with(b"...") => {
                out.push(Tok::Spread);
                i += 3;
            }
            b'{' | b'}' | b'(' | b')' | b'[' | b']' | b':' => {
                out.push(Tok::Punct(c));
                i += 1;
            }
            b'$' => return Err("a variable".into()),
            b'@' => return Err("a directive".into()),
            b'_' | b'a'..=b'z' | b'A'..=b'Z' => {
                let start = i;
                while i < b.len() && (b[i] == b'_' || b[i].is_ascii_alphanumeric()) {
                    i += 1;
                }
                out.push(Tok::Name(&text[start..i]));
            }
            b'-' | b'0'..=b'9' => {
                i = number(b, i)?;
                out.push(Tok::Scalar);
            }
            b'"' => {
                i = string(b, i)?;
                out.push(Tok::Scalar);
            }
            _ if text[i..].starts_with('\u{feff}') => i += '\u{feff}'.len_utf8(),
            _ => {
                let ch = text[i..].chars().next().unwrap_or_default();
                return Err(format!("unexpected character U+{:04X}", ch as u32));
            }
        }
    }
    Ok(out)
}

/// The end of the number at `i`: `-`, `0` or digits, then `.digits` and
/// an exponent, each optional.
fn number(b: &[u8], mut i: usize) -> Result<usize, String> {
    let digits = |from: usize| {
        let mut j = from;
        while b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j == from {
            Err("a number without digits".to_string())
        } else {
            Ok(j)
        }
    };
    if b[i] == b'-' {
        i += 1;
    }
    if b.get(i) == Some(&b'0') {
        i += 1;
        if b.get(i).is_some_and(u8::is_ascii_digit) {
            return Err("a number with a leading zero".into());
        }
    } else {
        i = digits(i)?;
    }
    if b.get(i) == Some(&b'.') {
        i = digits(i + 1)?;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        i += 1;
        if matches!(b.get(i), Some(b'+' | b'-')) {
            i += 1;
        }
        i = digits(i)?;
    }
    Ok(i)
}

/// The end of the string or block string at `i`.
fn string(b: &[u8], mut i: usize) -> Result<usize, String> {
    let control = |c: u8| Err(format!("control character U+{c:04X} in a string"));
    if b[i..].starts_with(b"\"\"\"") {
        i += 3;
        loop {
            match b.get(i) {
                None => return Err("a block string without its end".into()),
                Some(b'"') if b[i..].starts_with(b"\"\"\"") => return Ok(i + 3),
                Some(b'\\') if b[i + 1..].starts_with(b"\"\"\"") => i += 4,
                Some(&c) if c < 0x20 && !matches!(c, b'\t' | b'\n' | b'\r') => return control(c),
                Some(_) => i += 1,
            }
        }
    }
    i += 1;
    loop {
        match b.get(i) {
            None | Some(b'\n' | b'\r') => return Err("a string without its end".into()),
            Some(b'"') => return Ok(i + 1),
            Some(b'\\') => match b.get(i + 1) {
                Some(b'"' | b'/' | b'\\' | b'b' | b'f' | b'n' | b'r' | b't') => i += 2,
                Some(b'u')
                    if b.get(i + 2..i + 6)
                        .is_some_and(|h| h.iter().all(u8::is_ascii_hexdigit)) =>
                {
                    i += 6
                }
                _ => return Err("an escape Weaviate doesn't read".into()),
            },
            Some(&c) if c < 0x20 && c != b'\t' => return control(c),
            Some(_) => i += 1,
        }
    }
}

struct Reader<'a> {
    t: Vec<Tok<'a>>,
    i: usize,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Option<Tok<'a>> {
        self.t.get(self.i).copied()
    }

    fn next(&mut self) -> Option<Tok<'a>> {
        let t = self.peek();
        self.i += 1;
        t
    }

    fn is(&self, p: u8) -> bool {
        self.peek() == Some(Tok::Punct(p))
    }

    fn punct(&mut self, p: u8) -> Result<(), String> {
        match self.next() {
            Some(Tok::Punct(c)) if c == p => Ok(()),
            _ => Err(format!("expected «{}»", p as char)),
        }
    }

    fn name(&mut self) -> Result<&'a str, String> {
        match self.next() {
            Some(Tok::Name(n)) => Ok(n),
            _ => Err("expected a name".into()),
        }
    }

    /// One query and nothing after it.
    fn document(&mut self) -> Result<(), String> {
        match self.peek() {
            Some(Tok::Punct(b'{')) => {}
            Some(Tok::Name("query")) => {
                self.i += 1;
                if let Some(Tok::Name(_)) = self.peek() {
                    self.i += 1;
                }
            }
            Some(Tok::Name(w)) => return Err(w.to_string()),
            _ => return Err("not a GraphQL query".into()),
        }
        self.punct(b'{')?;
        let mut any = false;
        while !self.is(b'}') {
            let name = self.field_name()?;
            if !ROOT.contains(&name) {
                return Err(name.to_string());
            }
            self.field_rest(name, 1)?;
            any = true;
        }
        self.i += 1;
        if !any {
            return Err("an empty selection".into());
        }
        if self.peek().is_some() {
            return Err("more than one operation".into());
        }
        Ok(())
    }

    /// A field's name, after its alias if it has one.
    fn field_name(&mut self) -> Result<&'a str, String> {
        let first = self.name()?;
        if self.is(b':') {
            self.i += 1;
            return self.name();
        }
        Ok(first)
    }

    /// What follows a field's name: its arguments and its selection.
    fn field_rest(&mut self, name: &str, depth: usize) -> Result<(), String> {
        if self.is(b'(') {
            self.arguments(depth)?;
        }
        if self.is(b'{') {
            self.selection(name == "_additional", depth + 1)?;
        }
        Ok(())
    }

    /// `{ … }`: fields, and inline fragments whose fields are the
    /// selection's own (an `_additional`'s too). A named fragment's
    /// aren't in the text: refused.
    fn selection(&mut self, additional: bool, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err("nested too deep".into());
        }
        self.punct(b'{')?;
        let mut any = false;
        while !self.is(b'}') {
            if self.peek().is_none() {
                return Err("a selection without its end".into());
            }
            any = true;
            if self.peek() == Some(Tok::Spread) {
                self.i += 1;
                if self.peek() == Some(Tok::Name("on")) {
                    self.i += 1;
                    self.name()?;
                }
                if !self.is(b'{') {
                    return Err("a fragment spread".into());
                }
                self.selection(additional, depth + 1)?;
                continue;
            }
            let name = self.field_name()?;
            if additional && !ADDITIONAL.contains(&name) {
                return Err(format!("_additional {{ {name} }}"));
            }
            self.field_rest(name, depth)?;
        }
        self.i += 1;
        if any {
            Ok(())
        } else {
            Err("an empty selection".into())
        }
    }

    /// `(name: value …)`: every name listed, every value its shape.
    fn arguments(&mut self, depth: usize) -> Result<(), String> {
        self.punct(b'(')?;
        if self.is(b')') {
            return Err("empty arguments".into());
        }
        while !self.is(b')') {
            let name = self.name()?;
            let Some(&(_, shape)) = ARGUMENTS.iter().find(|(n, _)| *n == name) else {
                return Err(format!("argument {name}"));
            };
            self.punct(b':')?;
            self.value(shape, depth + 1)?;
        }
        self.i += 1;
        Ok(())
    }

    fn value(&mut self, shape: Shape, depth: usize) -> Result<(), String> {
        if depth > MAX_DEPTH {
            return Err("nested too deep".into());
        }
        match self.next() {
            // `true`, `null`, an enum value.
            Some(Tok::Scalar | Tok::Name(_)) => Ok(()),
            Some(Tok::Punct(b'[')) => {
                while !self.is(b']') {
                    if self.peek().is_none() {
                        return Err("a list without its end".into());
                    }
                    self.value(shape, depth + 1)?;
                }
                self.i += 1;
                Ok(())
            }
            Some(Tok::Punct(b'{')) => {
                while !self.is(b'}') {
                    let key = self.name()?;
                    let Some(sub) = shape.key(key) else {
                        return Err(format!("{key} in {shape:?}"));
                    };
                    self.punct(b':')?;
                    self.value(sub, depth + 1)?;
                }
                self.i += 1;
                Ok(())
            }
            _ => Err("expected a value".into()),
        }
    }
}

/// Whether a read for `driver` (whose language is GraphQL) may skip the
/// approval: `Ok` when it's one `SEARCH` or one GraphQL query that calls no
/// model (see the module's docs); `Err` says the first thing that isn't.
/// Only Weaviate's: its are the lists, and it enforces the read on the
/// server.
pub(crate) fn approval_free(driver: &str, query: &str) -> Result<(), String> {
    if driver != "weaviate" {
        return Err(format!("{driver}: GraphQL reads aren't checked"));
    }
    if let Some(body) = search_body(query) {
        return search_free(&body);
    }
    Reader {
        t: tokens(query)?,
        i: 0,
    }
    .document()
}

#[cfg(test)]
mod tests {
    use super::approval_free;

    fn weaviate(q: &str) -> Result<(), String> {
        approval_free("weaviate", q)
    }

    /// Searches over stored vectors, filters, keyword search, sorting,
    /// grouping and aggregates: nothing calls a model.
    #[test]
    fn mcp_weaviate_graphql_reads_without_model_calls_are_approval_free() {
        for q in [
            // A similarity search with a vector of its own, and a filter.
            r#"{ Get { Article(nearVector: {vector: [0.1, -0.2, 3e-2], distance: 0.3}, where: {path: ["year"], operator: GreaterThan, valueInt: 2000}, limit: 5) { title _additional { id distance certainty } } } }"#,
            // Aggregate: a filter with operands, grouped, top occurrences.
            r#"{ Aggregate { Article(where: {operator: And, operands: [{path: ["year"], operator: GreaterThan, valueInt: 2000}, {path: ["title"], operator: Like, valueText: "*vector*"}]}, groupBy: ["year"]) { groupedBy { path value } meta { count } title { count topOccurrences(limit: 3) { value occurs } } year { mean maximum } } } }"#,
            r#"{ Aggregate { Article(nearVector: {vector: [0.1, 0.2]}, objectLimit: 100, tenant: "t1") { meta { count } } } }"#,
            r#"{ Aggregate { Article(nearObject: {id: "00000000-0000-0000-0000-000000000001", certainty: 0.8}, limit: 10) { meta { count } } } }"#,
            // Explore, over every collection.
            r#"{ Explore(nearVector: {vector: [0.1, 0.2], certainty: 0.7}, limit: 3) { beacon className certainty distance } }"#,
            r#"{ Explore(nearObject: {beacon: "weaviate://localhost/Article/00000000-0000-0000-0000-000000000001"}, offset: 1) { beacon } }"#,
            // A named query: BM25 (keyword search), sorting, pages, aliases,
            // a property that shares a module field's name, comments.
            "query Books {\n  # nearText in a comment calls nothing\n  Get {\n    a: Article(bm25: {query: \"nearText\", properties: [\"title^2\"], searchOperator: {operator: Or, minimumOrTokensMatch: 2}}, sort: [{path: [\"year\"], order: desc}], offset: 10, autocut: 2) {\n      title\n      note: summary\n      _additional { score explainScore creationTimeUnix lastUpdateTimeUnix }\n    }\n    b: Article(after: \"00000000-0000-0000-0000-000000000001\", limit: 10, consistencyLevel: QUORUM) { title _additional { isConsistent vector vectors { text own } } }\n  }\n}",
            // Target vectors with weights, groupBy and its groups.
            r#"{ Get { Article(nearObject: {id: "00000000-0000-0000-0000-000000000001", targets: {targetVectors: ["text", "own"], combinationMethod: manualWeights, weights: {text: 0.7, own: 0.3}}, distance: 0.5}, groupBy: {path: ["year"], groups: 2, objectsPerGroup: 3}) { _additional { group { id count groupedBy { path value } maxDistance minDistance hits { title _additional { id distance } } } } } } }"#,
            r#"{ Get { Article(nearVector: {vectorPerTarget: {text: [0.1, 0.2], own: [[0.1], [0.2]]}, targetVectors: ["text", "own"]}, group: {type: merge, force: 0.5}) { title } } }"#,
            // A cross-reference with an inline fragment, a geo filter.
            r#"{ Get { Article(limit: 2, where: {path: ["at"], operator: WithinGeoRange, valueGeoRange: {geoCoordinates: {latitude: 52.3, longitude: 4.9}, distance: {max: 2000}}}) { wrote { ... on Author { name _additional { id } } } ... { title } } } }"#,
            // Strings and block strings that say what a model call would.
            "{ Get { Article(where: {path: [\"t\"], operator: Equal, valueText: \"nearText: {concepts: [\\\"x\\\"]} } generate(\"}) { t } } }",
            "{ Get { Article(bm25: {query: \"\"\"\n  ) { _additional { generate } } \\\"\"\" hybrid\n\"\"\"}) { t } } }",
            "{\r\n  Get { Article { title } }\r\n}\r\n",
            "\u{feff}{ Get { Article { title }, }, }",
        ] {
            assert_eq!(weaviate(q), Ok(()), "{q}");
        }
    }

    /// Search arguments and `_additional` fields that make Weaviate call a
    /// vectorizer, a generative model, a reranker or another module: the
    /// user's AI provider bills them.
    #[test]
    fn mcp_weaviate_graphql_model_calls_need_approval() {
        for arg in [
            "nearText: {concepts: [\"x\"]}",
            "nearImage: {image: \"aGk=\"}",
            "nearAudio: {audio: \"aGk=\"}",
            "nearVideo: {video: \"aGk=\"}",
            "nearThermal: {thermal: \"aGk=\"}",
            "nearDepth: {depth: \"aGk=\"}",
            "nearIMU: {imu: \"aGk=\"}",
            "ask: {question: \"x\"}",
            "hybrid: {query: \"x\"}",
            "hybrid: {query: \"x\", vector: [0.1], alpha: 0.5}",
            // A key that isn't on the argument's list.
            "nearVector: {vector: [0.1], moveTo: {concepts: [\"x\"], force: 0.5}}",
            "where: {path: [\"t\"], operator: Equal, valueText: \"x\", nearText: {concepts: [\"y\"]}}",
            "groupBy: {path: [\"t\"], hybrid: {query: \"x\"}}",
            "nearObject: {id: \"x\", targets: {targetVectors: [\"a\"], nearText: {concepts: [\"y\"]}}}",
            // An argument nobody listed.
            "foo: 1",
            "limit: {nearText: {concepts: [\"x\"]}}",
        ] {
            for q in [
                format!("{{ Get {{ Article({arg}) {{ title }} }} }}"),
                format!("{{ Aggregate {{ Article({arg}) {{ meta {{ count }} }} }} }}"),
                format!("{{ Explore({arg}) {{ beacon }} }}"),
            ] {
                assert!(weaviate(&q).is_err(), "{q}");
            }
        }
        for q in [
            r#"{ Get { Article(limit: 1) { title _additional { generate(singleResult: {prompt: "x"}) { singleResult } } } } }"#,
            r#"{ Get { Article(limit: 1) { title _additional { rerank(property: "title", query: "x") { score } } } } }"#,
            r#"{ Get { Article(limit: 1) { _additional { summary(properties: ["title"]) { result } } } } }"#,
            r#"{ Get { Article(limit: 1) { _additional { spellCheck { changes { original } } } } } }"#,
            r#"{ Get { Article(limit: 1) { _additional { answer { result } } } } }"#,
            r#"{ Get { Article(limit: 1) { _additional { featureProjection(dimensions: 2) { vector } } } } }"#,
            // An alias doesn't hide the field it names.
            r#"{ Get { Article(limit: 1) { _additional { id: generate(groupedResult: {task: "x"}) { groupedResult } } } } }"#,
            r#"{ Get { Article(limit: 1) { meta: _additional { rerank(property: "t", query: "x") { score } } } } }"#,
            // Neither does an inline fragment or a cross-reference.
            r#"{ Get { Article(limit: 1) { _additional { ... { generate(singleResult: {prompt: "x"}) { singleResult } } } } } }"#,
            r#"{ Get { Article { wrote { ... on Author { _additional { generate(singleResult: {prompt: "x"}) { singleResult } } } } } } }"#,
            r#"{ Get { Article { wrote(nearText: {concepts: ["x"]}) { name } } } }"#,
            // A number glued to a name is two tokens for Weaviate.
            r#"{ Get { Article(limit: 1nearText: {concepts: ["x"]}) { title } } }"#,
        ] {
            assert!(weaviate(q).is_err(), "{q}");
        }
        // Refused for the name that calls the model, not by accident.
        for (q, why) in [
            (
                r#"{ Get { Article(nearText: {concepts: ["x"]}) { title } } }"#,
                "argument nearText",
            ),
            (
                r#"{ Get { Article(limit: 1, hybrid: {query: "x"}) { title } } }"#,
                "argument hybrid",
            ),
            (
                r#"{ Get { Article(limit: 1nearText: {concepts: ["x"]}) { title } } }"#,
                "argument nearText",
            ),
            (
                r#"{ Get { A(nearVector: {vector: [0.1], moveTo: {concepts: ["x"]}}) { t } } }"#,
                "moveTo in NearVector",
            ),
            (
                r#"{ Get { A { _additional { id: generate(singleResult: {prompt: "x"}) { singleResult } } } } }"#,
                "_additional { generate }",
            ),
            (
                r#"{ Get { A { m: _additional { ... on X { rerank(property: "t", query: "x") { score } } } } } }"#,
                "_additional { rerank }",
            ),
        ] {
            assert_eq!(weaviate(q), Err(why.to_string()), "{q}");
        }
    }

    /// Only one plain query runs without asking: what the driver's
    /// `run_read_only` sends to `/v1/graphql`, read the way Weaviate's
    /// GraphQL library reads it.
    #[test]
    fn mcp_weaviate_graphql_anything_but_one_plain_query_needs_approval() {
        for q in [
            // Two operations.
            "query A { Get { A { x } } }\nquery B { Get { B { y } } }",
            "{ Get { A { x } } } { Get { B { y } } }",
            // REST, even GraphQL through REST.
            "GET /v1/schema",
            "POST /v1/graphql\n{\"query\": \"{ Get { A { x } } }\"}",
            "DELETE /v1/schema/A",
            // A mutation (Weaviate has none: the server refuses it too).
            "mutation { Delete { A { x } } }",
            "subscription { Get { A { x } } }",
            // Fragments, variables, directives.
            "{ Get { A { ...F } } }\nfragment F on A { x }",
            "query Q($v: Int) { Get { A(limit: $v) { x } } }",
            "{ Get { A(limit: $v) { x } } }",
            "{ Get { A { x @include(if: true) } } }",
            "query Q @live { Get { A { x } } }",
            // Fields other than Get, Aggregate and Explore at the root.
            "{ __schema { types { name } } }",
            "{ __typename }",
            "{ Delete { A { x } } }",
            // Not GraphQL, or not read to its end.
            "SELECT 1",
            "",
            "  \n ",
            "# only a comment",
            "{ Get { A { x }",
            "{ Get { A { x } } } }",
            "{ Get { } }",
            "{ Get { A() { x } } }",
            "// a note\n{ Get { A { x } } }",
            "{ Get { A { x } } }.",
            "{\u{a0}Get { A { x } } }",
            "{ Get { A(where: {path: [\"t\"], operator: Equal, valueText: \"open\n\"}) { x } } }",
            "{ Get { A(limit: 01) { x } } }",
            "{ Get { A(where: {path: [\"t\"], operator: Equal, valueText: \"\\q\"}) { x } } }",
            // A carriage return alone ends a GraphQL comment but not the
            // console's line: the console would send the `nearText` query
            // and leave out the comment lines around it.
            "# c\r{ Get { A(where: {path: [\"t\"], operator: Equal, valueText: \"\"\"\n{ Get { A(nearText: {concepts: [\"x\"]}) { t } } }\n# \"\"\"}) { t } } }",
        ] {
            assert!(weaviate(q).is_err(), "{q:?}");
        }
        for (q, why) in [
            (
                "query A { Get { A { x } } }\nquery B { Get { B { y } } }",
                "more than one operation",
            ),
            ("mutation { Delete { A { x } } }", "mutation"),
            ("{ Get { A(limit: $v) { x } } }", "a variable"),
            ("{ Get { A { x @include(if: true) } } }", "a directive"),
            ("{ Get { A { ...F } } }\nfragment F on A { x }", "a fragment spread"),
            ("{ __schema { types { name } } }", "__schema"),
            (
                "# c\r{ Get { A(where: {path: [\"t\"], operator: Equal, valueText: \"\"\"\n{ Get { A(nearText: {concepts: [\"x\"]}) { t } } }\n# \"\"\"}) { t } } }",
                "a carriage return alone",
            ),
        ] {
            assert_eq!(weaviate(q), Err(why.to_string()), "{q:?}");
        }
        // Without the carriage return, the same text reads as one query
        // whose `nearText` is inside a block string; the driver sends it
        // whole (`readonly::enforced_graphql`), so Weaviate reads it so too.
        assert_eq!(
            weaviate("# c\n{ Get { A(where: {path: [\"t\"], operator: Equal, valueText: \"\"\"\n{ Get { A(nearText: {concepts: [\"x\"]}) { t } } }\n# \"\"\"}) { t } } }"),
            Ok(())
        );
        // Only Weaviate's GraphQL is checked.
        assert!(approval_free("other", "{ Get { A { x } } }").is_err());
    }

    /// gRPC searches over stored vectors and objects, with filters,
    /// keyword search, sorting, groups and pages: nothing calls a model.
    #[test]
    fn mcp_weaviate_search_reads_without_model_calls_are_approval_free() {
        for q in [
            r#"SEARCH {"collection": "Article", "limit": 5, "nearVector": {"vector": [0.1, -0.2], "distance": 0.3}, "filters": {"operator": "OPERATOR_GREATER_THAN", "target": {"property": "year"}, "valueInt": 2000}, "metadata": {"uuid": true, "distance": true}}"#,
            "SEARCH\n{\n  \"collection\": \"Article\",\n  \"bm25Search\": {\"query\": \"nearText\"},\n  \"sortBy\": [{\"path\": [\"year\"]}],\n  \"groupBy\": {\"path\": [\"year\"], \"numberOfGroups\": 2},\n  \"offset\": 10, \"autocut\": 1, \"after\": \"\", \"tenant\": \"t1\",\n  \"consistencyLevel\": \"CONSISTENCY_LEVEL_ONE\",\n  \"properties\": {\"nonRefProperties\": [\"hybrid\"]}\n}",
            // The .proto's names, the API flags, CRLF and blanks around.
            "\r\n search {\"collection\": \"A\", \"near_object\": {\"id\": \"x\"}, \"sort_by\": [], \"uses_123_api\": true, \"uses125Api\": true, \"uses127Api\": true}\r\n",
            r#"SEARCH{"collection": "A", "group_by": {"path": ["y"]}, "bm25_search": {"query": "x"}}"#,
        ] {
            assert_eq!(weaviate(q), Ok(()), "{q:?}");
        }
    }

    /// Searches that make Weaviate call a vectorizer, a generative model or
    /// a reranker, and what isn't one plain `SEARCH`.
    #[test]
    fn mcp_weaviate_search_model_calls_and_the_rest_need_approval() {
        for (field, why) in [
            (r#""nearText": {"query": ["x"]}"#, "field nearText"),
            (r#""near_text": {"query": ["x"]}"#, "field near_text"),
            (r#""hybridSearch": {"query": "x"}"#, "field hybridSearch"),
            (r#""hybrid_search": {"query": "x"}"#, "field hybrid_search"),
            (r#""nearImage": {"image": "aGk="}"#, "field nearImage"),
            (r#""nearAudio": {"audio": "aGk="}"#, "field nearAudio"),
            (r#""nearVideo": {"video": "aGk="}"#, "field nearVideo"),
            (r#""nearDepth": {"depth": "aGk="}"#, "field nearDepth"),
            (r#""nearThermal": {"thermal": "aGk="}"#, "field nearThermal"),
            (r#""nearImu": {"imu": "aGk="}"#, "field nearImu"),
            (
                r#""generative": {"single": {"prompt": "x"}}"#,
                "field generative",
            ),
            (
                r#""rerank": {"property": "t", "query": "x"}"#,
                "field rerank",
            ),
            (r#""boost": {"weight": 1}"#, "field boost"),
            (r#""foo": 1"#, "field foo"),
            (r#""limit": 1, "limit": 2"#, "limit twice"),
            (r#""limit": 1, "LIMIT": 2"#, "field LIMIT"),
            (
                r#""nearVector": {"vector": [1]}, "near_vector": {"vector": [1]}"#,
                "near_vector twice",
            ),
        ] {
            let q = format!("SEARCH {{\"collection\": \"A\", {field}}}");
            assert_eq!(weaviate(&q), Err(why.to_string()), "{q}");
        }
        for q in [
            // Not exactly one SEARCH: comments around, two, another kind.
            "# a note\nSEARCH {\"collection\": \"A\"}",
            "SEARCH {\"collection\": \"A\"}\n# after",
            "SEARCH {\"collection\": \"A\"}\n\nSEARCH {\"collection\": \"B\"}",
            "SEARCH {\"collection\": \"A\"} {}",
            "AGGREGATE {\"collection\": \"A\", \"objectsCount\": true}",
            "SEARCH [1]",
            "SEARCH",
            "SEARCHES {\"collection\": \"A\"}",
            "SEARCH {\"collection\": \"A\"",
            "SEARCH /v1/objects",
        ] {
            assert!(weaviate(q).is_err(), "{q:?}");
        }
        // Only Weaviate's.
        assert!(approval_free("other", "SEARCH {\"collection\": \"A\"}").is_err());
        assert_eq!(super::json_name("uses_123_api"), "uses123Api");
        assert_eq!(super::json_name("near_imu"), "nearImu");
    }

    /// Deep nesting is refused, not a stack overflow.
    #[test]
    fn mcp_weaviate_graphql_deep_nesting_needs_approval() {
        let n = 100_000;
        let list = format!(
            "{{ Get {{ A(limit: {}{}) {{ x }} }} }}",
            "[".repeat(n),
            "]".repeat(n)
        );
        assert!(weaviate(&list).is_err());
        let fields = format!("{{ Get {}{} }}", "{ a ".repeat(n), "}".repeat(n));
        assert!(weaviate(&fields).is_err());
        let fragments = format!(
            "{{ Get {{ A {} x {} }} }}",
            "... { ".repeat(n),
            "}".repeat(n)
        );
        assert!(weaviate(&fragments).is_err());
    }
}
