//! The data grid's column filters and sort on the browse (the console's
//! `SEARCH` of every property, see `collection::browse`; a GraphQL `Get`,
//! as the browse was before and as a user may write it, takes them too).
//!
//! - **Filters** become the search's `filters` (the `Get`'s `where`), one
//!   condition per column joined with `And`. Weaviate types each value by
//!   the property's data type (text, integer, number, boolean, a date as
//!   RFC 3339 text), which the browse says in a comment line per property
//!   (`# name: type`; after each property in a `Get`). `id` filters by
//!   `_id`. "Contains", "starts with" and "ends with" are `Like` with `*`:
//!   Weaviate matches it against each word of the text as the property
//!   tokenizes it, so the three work on a whole value (`field`
//!   tokenization), and "contains" also on words when what is sought is one
//!   word. Weaviate doesn't index empty texts, so "is empty" is refused, and
//!   so are SQL conditions and properties it can't filter (geo coordinates,
//!   phone numbers, blobs, objects, vectors): the grid filters the rows it
//!   loaded.
//! - **References** filter by the id they point at, which is how the grid
//!   jumps along them (they're foreign keys to the target's `id`, see
//!   `deps`): a reference column by the target collection's `_id` (path
//!   `[<property>, <Target>, "id"]`) on each collection it points at, and
//!   `id` by a reference cell's beacons (those that name this collection).
//! - **Sort** is the search's `sortBy` (the `Get`'s `sort`), by one or
//!   more properties (`_id` for the id) of a type Weaviate sorts.
//!
//! The conditions are written as `where`s (REST's JSON) and then sent as
//! gRPC's `Filters` (see `filtered`) or as a GraphQL literal.

use crate::console::{parse_located, Unit};
use crate::filtered::{from_where, gql_value, graphql_literal};
use crate::gql;
use crate::grpc::json::{self, FILTERS};
use crate::grpc::proto::{filters::Operator, Filters};
use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
use dbine_driver_elasticsearch::json::J;
use serde_json::Value;

/// A property as the browse's comment describes it.
struct Prop {
    name: String,
    /// Its data type, `[]` and all.
    ty: String,
    tokenization: Option<String>,
}

impl Prop {
    fn base(&self) -> &str {
        self.ty.strip_suffix("[]").unwrap_or(&self.ty)
    }
}

/// A property's type as a comment writes it: `type (tokenization)`.
fn prop_of(name: &str, comment: &str) -> Option<Prop> {
    let name: String = name
        .trim()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() {
        return None;
    }
    let comment = comment.trim();
    let (ty, tokenization) = match comment.strip_suffix(')').and_then(|c| c.split_once(" (")) {
        Some((t, k)) => (t.to_string(), Some(k.to_string())),
        None => (comment.to_string(), None),
    };
    Some(Prop {
        name,
        ty,
        tokenization,
    })
}

/// The properties the browse's comments name: `# name: type (tokenization)`
/// above a `SEARCH`, or `name … # type (tokenization)` in a `Get`.
fn props(browse: &str) -> Vec<Prop> {
    browse
        .lines()
        .filter_map(|l| {
            if let Some(rest) = l.trim_start().strip_prefix("# ") {
                let (name, comment) = rest.split_once(": ")?;
                return prop_of(name, comment);
            }
            let (field, comment) = l.split_once(" # ")?;
            prop_of(field, comment)
        })
        .collect()
}

/// Why the grid's filters can't go on this query: they're applied to the
/// loaded rows.
const NO_FILTER: &str =
    "no se pudo agregar el filtro a la consulta de este objeto: se aplica en la grilla";
/// Why the grid's sort can't go on this query.
const NO_SORT: &str =
    "no se pudo agregar el orden a la consulta de este objeto: se ordenan las filas cargadas";

/// The browse's collection field, parsed: what the filters and the sort go
/// on; `why` when it has none.
fn class_field<'a>(defs: &'a [gql::Definition], why: &str) -> Result<&'a gql::Field> {
    gql::top_field(defs, "Get")
        .and_then(|g| g.fields().into_iter().next())
        .ok_or_else(|| Error::Unsupported(why.to_string()))
}

fn parse(browse: &str, why: &str) -> Result<Vec<gql::Definition>> {
    gql::parse(browse).map_err(|_| Error::Unsupported(why.to_string()))
}

/// The query with argument `name` set to `value`: in place of the one it
/// had, or added to the collection's arguments.
fn set_arg(text: &str, field: &gql::Field, name: &str, value: &str) -> String {
    if let Some(a) = field.arg(name) {
        return format!("{}{value}{}", &text[..a.value_start], &text[a.value_end..]);
    }
    match &field.args {
        Some(args) => format!(
            "{}, {name}: {value}{}",
            &text[..args.close],
            &text[args.close..]
        ),
        None => format!(
            "{}({name}: {value}){}",
            &text[..field.name_end],
            &text[field.name_end..]
        ),
    }
}

/// A date as Weaviate takes it: RFC 3339 (a date alone is its midnight, in
/// UTC; a time without a zone, UTC).
pub(crate) fn rfc3339(s: &str) -> Option<String> {
    let t = s.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        // As Weaviate writes it: a `T`, and `Z` for UTC.
        return Some(d.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true));
    }
    let utc = |d: chrono::NaiveDateTime| {
        let fmt = if d.and_utc().timestamp_subsec_nanos() == 0 {
            "%Y-%m-%dT%H:%M:%SZ"
        } else {
            "%Y-%m-%dT%H:%M:%S%.fZ"
        };
        d.format(fmt).to_string()
    };
    // With a zone (`2024-01-31 10:00:00+02:00`, as transfers carry it).
    for f in ["%Y-%m-%d %H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%#z"] {
        if let Ok(d) = chrono::DateTime::parse_from_str(t, f) {
            return Some(d.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true));
        }
    }
    for f in [
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(t, f) {
            return Some(utc(d));
        }
    }
    chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(utc)
}

fn text_j(s: &str) -> J {
    J::Str(s.to_string())
}

/// The `value…` key and the value of `v` for a property of type `base`.
fn typed(column: &str, base: &str, v: &Value) -> Result<(&'static str, J)> {
    // Each type's own sentence.
    let shown = match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let not_int = || Error::Query(format!("«{column}» es int: «{shown}» no es un entero."));
    let not_number = || Error::Query(format!("«{column}» es number: «{shown}» no es un número."));
    let not_bool = || {
        Error::Query(format!(
            "«{column}» es boolean: «{shown}» no es true ni false."
        ))
    };
    let not_date = || Error::Query(format!("«{column}» es date: «{shown}» no es una fecha."));
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    Ok(match base {
        "text" | "uuid" | "id" => ("valueText", text_j(&text(v))),
        "int" => {
            let n = match v {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            };
            ("valueInt", J::Num(n.ok_or_else(not_int)?.into()))
        }
        "number" => {
            let n = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|n| n.is_finite())
            .ok_or_else(not_number)?;
            let j = if n.fract() == 0.0 && n.abs() < 9e15 {
                J::Num((n as i64).into())
            } else {
                serde_json::Number::from_f64(n).map_or(J::Null, J::Num)
            };
            ("valueNumber", j)
        }
        "boolean" => {
            let b = match v {
                Value::Bool(b) => Some(*b),
                Value::String(s) => s.trim().parse::<bool>().ok(),
                _ => None,
            };
            ("valueBoolean", J::Bool(b.ok_or_else(not_bool)?))
        }
        "date" => (
            "valueDate",
            text_j(&rfc3339(&text(v)).ok_or_else(not_date)?),
        ),
        _ => {
            return Err(Error::Unsupported(format!(
                "Weaviate no filtra «{column}» ({base}) por valor: el filtro se aplica en la grilla"
            )))
        }
    })
}

/// A `where` on one path.
fn operand(path: &[&str], op: &str, key: &str, value: J) -> J {
    J::Obj(vec![
        (
            "path".into(),
            J::Arr(path.iter().map(|p| text_j(p)).collect()),
        ),
        ("operator".into(), text_j(op)),
        (key.into(), value),
    ])
}

/// A `where` joining others.
fn group(op: &str, items: Vec<J>) -> J {
    J::Obj(vec![
        ("operator".into(), text_j(op)),
        ("operands".into(), J::Arr(items)),
    ])
}

fn first(f: &ColumnFilter) -> Result<&Value> {
    f.values
        .first()
        .ok_or_else(|| Error::Query(format!("el filtro de «{}» necesita un valor", f.column)))
}

fn values(f: &ColumnFilter) -> Result<&[Value]> {
    if f.values.is_empty() {
        return Err(Error::Query(format!(
            "el filtro de «{}» necesita al menos un valor",
            f.column
        )));
    }
    Ok(&f.values)
}

/// `Like`'s pattern for a text, or why Weaviate can't: it matches the
/// pattern against each token of the text.
fn like(f: &ColumnFilter, p: &Prop, prefix: &str, suffix: &str) -> Result<J> {
    let v = match first(f)? {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if v.contains(['*', '?']) {
        return Err(Error::Unsupported(format!(
            "Weaviate no busca * ni ? como texto (son comodines de Like): el filtro de «{}» se aplica en la grilla",
            f.column
        )));
    }
    let tokenization = p.tokenization.as_deref().unwrap_or("word");
    let anywhere = prefix == "*" && suffix == "*";
    let needle = match tokenization {
        "field" => v,
        // A word, matched against each word (lower case).
        "word" if anywhere && !v.is_empty() && v.chars().all(char::is_alphanumeric) => v.to_lowercase(),
        "lowercase" if anywhere && !v.is_empty() && !v.contains(char::is_whitespace) => v.to_lowercase(),
        "whitespace" if anywhere && !v.is_empty() && !v.contains(char::is_whitespace) => v,
        _ => {
            return Err(Error::Unsupported(format!(
                "Weaviate busca dentro de «{}» palabra por palabra ({tokenization}): solo encuentra una palabra entera o un pedazo de una, no un texto que cruza palabras ni el principio o el final del valor; el filtro se aplica en la grilla",
                f.column
            )))
        }
    };
    Ok(operand(
        &[&p.name],
        "Like",
        "valueText",
        text_j(&format!("{prefix}{needle}{suffix}")),
    ))
}

/// The object ids a filter value names: a UUID, a beacon
/// (`weaviate://localhost/<Class>/<uuid>` or `weaviate://localhost/<uuid>`)
/// or a reference cell's beacons (a JSON list, or its text). With `class`,
/// only the beacons of that collection (or of none).
fn ids_of(v: &Value, class: Option<&str>) -> Vec<String> {
    let one = |s: &str, out: &mut Vec<String>| {
        let s = s.trim();
        let (named, id) = match s.strip_prefix("weaviate://") {
            Some(rest) => {
                let parts: Vec<&str> = rest.split('/').collect();
                match parts.as_slice() {
                    [_, c, id] => (Some(*c), *id),
                    [_, id] => (None, *id),
                    _ => return,
                }
            }
            None => (None, s),
        };
        if uuid::Uuid::parse_str(id).is_err() {
            return;
        }
        if class.is_none_or(|c| named.is_none_or(|n| n == c)) && !out.iter().any(|x| x == id) {
            out.push(id.to_lowercase());
        }
    };
    let mut out = Vec::new();
    match v {
        Value::String(s) if s.trim_start().starts_with(['[', '{']) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(s) {
                return ids_of(&parsed, class);
            }
        }
        Value::String(s) => one(s, &mut out),
        Value::Array(items) => {
            for i in items {
                for id in ids_of(i, class) {
                    if !out.contains(&id) {
                        out.push(id);
                    }
                }
            }
        }
        Value::Object(o) => {
            if let Some(Value::String(b)) = o.get("beacon") {
                one(b, &mut out);
            }
        }
        _ => {}
    }
    out
}

/// A reference column's filter: by the id it points at, on each of its
/// target collections.
fn reference_condition(f: &ColumnFilter, p: &Prop) -> Result<J> {
    let mut ids = Vec::new();
    for v in values(f)? {
        let found = ids_of(v, None);
        if found.is_empty() {
            return Err(Error::Unsupported(format!(
                "Weaviate filtra la referencia «{}» por el id del objeto al que apunta, y «{}» no lo es: el filtro se aplica en la grilla",
                f.column,
                match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                }
            )));
        }
        for id in found {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    let (op, value) = match (f.op, ids.as_slice()) {
        (FilterOp::Eq, [one]) => ("Equal", text_j(one)),
        (FilterOp::Eq | FilterOp::In, _) => (
            "ContainsAny",
            J::Arr(ids.iter().map(|i| text_j(i)).collect()),
        ),
        _ => {
            return Err(Error::Unsupported(format!(
                "Weaviate filtra la referencia «{}» solo por los ids a los que apunta: el filtro se aplica en la grilla",
                f.column
            )))
        }
    };
    let targets: Vec<J> =
        p.ty.split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| operand(&[&p.name, t, "id"], op, "valueText", value.clone()))
            .collect();
    Ok(match targets.len() {
        1 => targets.into_iter().next().unwrap_or(J::Null),
        _ => group("Or", targets),
    })
}

/// One column's filter as a `where` operand; `None`: no condition.
/// `class`: the browsed collection.
fn condition(f: &ColumnFilter, props: &[Prop], class: &str) -> Result<Option<J>> {
    let name = f.column.strip_prefix("properties.").unwrap_or(&f.column);
    let id;
    let p = if f.column == "id" {
        id = Prop {
            name: "id".into(),
            ty: "id".into(),
            tokenization: None,
        };
        &id
    } else {
        props.iter().find(|p| p.name == name).ok_or_else(|| {
            Error::Unsupported(format!(
                "Weaviate filtra solo por las propiedades de la colección y por id: «{}» se filtra en la grilla",
                f.column
            ))
        })?
    };
    let base = p.base();
    let is_text = base == "text";
    let path: [&str; 1] = [&p.name];
    let sql =
        || Error::Unsupported("Weaviate no toma condiciones SQL: se filtran en la grilla".into());
    let cmp = |op: &str| -> Result<J> {
        if !matches!(base, "text" | "int" | "number" | "date") || p.ty.ends_with("[]") {
            return Err(Error::Unsupported(format!(
                "Weaviate compara con mayor y menor solo textos, números y fechas: el filtro de «{}» se aplica en la grilla",
                f.column
            )));
        }
        let (k, v) = typed(&f.column, base, first(f)?)?;
        Ok(operand(&path, op, k, v))
    };
    let eq = |v: &Value, op: &str| -> Result<J> {
        let (k, v) = typed(&f.column, base, v)?;
        Ok(operand(&path, op, k, v))
    };
    let list = |op: &str| -> Result<J> {
        let mut key = "valueText";
        let mut items = Vec::new();
        for v in values(f)? {
            let (k, l) = typed(&f.column, base, v)?;
            key = k;
            items.push(l);
        }
        Ok(operand(&path, op, key, J::Arr(items)))
    };
    let is_null = |yes: bool| operand(&path, "IsNull", "valueBoolean", J::Bool(yes));
    if base == "id" {
        // A reference cell, or a beacon: the ids of this collection it names.
        let beacons: Vec<String> = values(f)
            .map(|vs| vs.iter().flat_map(|v| ids_of(v, Some(class))).collect())
            .unwrap_or_default();
        let plain = f
            .values
            .iter()
            .all(|v| matches!(v, Value::String(s) if uuid::Uuid::parse_str(s.trim()).is_ok()));
        if matches!(f.op, FilterOp::Eq | FilterOp::In) && !plain && !beacons.is_empty() {
            return Ok(Some(match beacons.as_slice() {
                [one] => operand(&["id"], "Equal", "valueText", text_j(one)),
                many => operand(
                    &["id"],
                    "ContainsAny",
                    "valueText",
                    J::Arr(many.iter().map(|i| text_j(i)).collect()),
                ),
            }));
        }
        return Ok(Some(match f.op {
            FilterOp::Eq => eq(first(f)?, "Equal")?,
            FilterOp::Ne => eq(first(f)?, "NotEqual")?,
            FilterOp::In => list("ContainsAny")?,
            FilterOp::NotIn => list("ContainsNone")?,
            FilterOp::NotNull | FilterOp::NotEmpty => return Ok(None),
            _ => {
                return Err(Error::Unsupported(
                    "Weaviate filtra el id solo por igualdad o por una lista de ids: el filtro se aplica en la grilla".into(),
                ))
            }
        }));
    }
    if base.starts_with(|c: char| c.is_ascii_uppercase()) {
        return reference_condition(f, p).map(Some);
    }
    let filterable = matches!(
        base,
        "text" | "int" | "number" | "boolean" | "date" | "uuid"
    );
    if !filterable {
        return Err(Error::Unsupported(format!(
            "Weaviate no filtra «{}» ({}): el filtro se aplica en la grilla",
            f.column, p.ty
        )));
    }
    Ok(Some(match f.op {
        FilterOp::Eq => eq(first(f)?, "Equal")?,
        FilterOp::Ne => eq(first(f)?, "NotEqual")?,
        FilterOp::Gt => cmp("GreaterThan")?,
        FilterOp::Ge => cmp("GreaterThanEqual")?,
        FilterOp::Lt => cmp("LessThan")?,
        FilterOp::Le => cmp("LessThanEqual")?,
        FilterOp::Contains if is_text => like(f, p, "*", "*")?,
        FilterOp::NotContains if is_text => group("Not", vec![like(f, p, "*", "*")?]),
        FilterOp::StartsWith if is_text => like(f, p, "", "*")?,
        FilterOp::EndsWith if is_text => like(f, p, "*", "")?,
        FilterOp::Contains | FilterOp::NotContains | FilterOp::StartsWith | FilterOp::EndsWith => {
            return Err(Error::Unsupported(format!(
                "Weaviate busca un texto dentro de otro solo en propiedades de texto: el filtro de «{}» se aplica en la grilla",
                f.column
            )))
        }
        FilterOp::IsNull => is_null(true),
        FilterOp::NotNull => is_null(false),
        FilterOp::IsEmpty | FilterOp::NotEmpty => {
            return Err(Error::Unsupported(
                "Weaviate no indexa los textos vacíos: el filtro se aplica en la grilla".into(),
            ))
        }
        FilterOp::In => list("ContainsAny")?,
        FilterOp::NotIn => list("ContainsNone")?,
        FilterOp::IsTrue => eq(&Value::Bool(true), "Equal")?,
        FilterOp::IsFalse => eq(&Value::Bool(false), "Equal")?,
        FilterOp::TrueOrNull => group("Or", vec![eq(&Value::Bool(true), "Equal")?, is_null(true)]),
        FilterOp::FalseOrNull => group("Or", vec![eq(&Value::Bool(false), "Equal")?, is_null(true)]),
        FilterOp::Sql | FilterOp::SqlRight => return Err(sql()),
    }))
}

/// The browse as the console's `SEARCH`: the lines above it (the types'
/// comments) and its request.
struct SearchText<'a> {
    head: &'a str,
    request: Vec<(String, J)>,
}

impl<'a> SearchText<'a> {
    /// `text` when it's one `SEARCH` with a JSON object.
    fn read(text: &'a str) -> Option<Self> {
        let units = parse_located(text).ok()?;
        let [one] = units.as_slice() else {
            return None;
        };
        let Unit::Search(body) = &one.unit else {
            return None;
        };
        let J::Obj(request) = J::parse(body).ok()? else {
            return None;
        };
        Some(SearchText {
            head: &text[..one.offset],
            request,
        })
    }

    fn get(&self, key: &str) -> Option<&J> {
        self.request.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// `key` set to `value`, in place of `others` too (the same field's
    /// other spelling).
    fn set(&mut self, key: &str, others: &[&str], value: J) {
        let at = self
            .request
            .iter()
            .position(|(k, _)| k == key || others.contains(&k.as_str()));
        self.request
            .retain(|(k, _)| k != key && !others.contains(&k.as_str()));
        let at = at.unwrap_or(self.request.len()).min(self.request.len());
        self.request.insert(at, (key.to_string(), value));
    }

    fn write(&self) -> String {
        format!(
            "{}SEARCH\n{}",
            self.head,
            crate::collection::layout(&J::Obj(self.request.clone()))
        )
    }

    fn filtered(mut self, filters: &[ColumnFilter]) -> Result<String> {
        let props = props(self.head);
        let class = self
            .get("collection")
            .and_then(J::as_str)
            .unwrap_or_default()
            .to_string();
        let mut parts: Vec<Filters> = Vec::new();
        if let Some(old) = self.get("filters") {
            parts.push(
                json::parse::<Filters>(FILTERS, &old.compact()).map_err(|e| {
                    Error::Unsupported(format!(
                        "el filtro que la búsqueda ya tiene no es un Filters de Weaviate ({}): el de la grilla se aplica en las filas cargadas",
                        e.message
                    ))
                })?,
            );
        }
        parts.extend(conditions(filters, &props, &class)?);
        let Some(value) = joined(parts) else {
            return Ok(self.write());
        };
        self.set("filters", &[], value);
        Ok(self.write())
    }
}

/// The browse's `SEARCH` finding the objects that pass any of `groups`
/// (each group's filters joined with `And`, the groups with `Or`), for
/// "Buscar en la base" › Datos. Each group is its first alternative
/// Weaviate can filter; a group with none (a property of a type it doesn't
/// compare that way) is left out. `None`: no group can be. A browse that
/// isn't a `SEARCH` is refused.
pub(crate) fn any_filtered(
    browse: &str,
    groups: &[Vec<Vec<ColumnFilter>>],
) -> Result<Option<String>> {
    let Some(mut s) = SearchText::read(browse) else {
        return Err(Error::Unsupported(NO_FILTER.into()));
    };
    let props = props(s.head);
    let class = s
        .get("collection")
        .and_then(J::as_str)
        .unwrap_or_default()
        .to_string();
    let mut any: Option<Filters> = None;
    for alternatives in groups {
        let Some(all) = alternatives.iter().find_map(|g| {
            let parts = conditions(g, &props, &class).ok()?;
            parts.into_iter().reduce(crate::filtered::and)
        }) else {
            continue;
        };
        any = Some(match any {
            Some(a) => crate::filtered::or(a, all),
            None => all,
        });
    }
    let Some(any) = any else {
        return Ok(None);
    };
    s.set(
        "filters",
        &[],
        J::parse(&json::to_text(FILTERS, &any)).unwrap_or(J::Null),
    );
    Ok(Some(s.write()))
}

/// Each filter as gRPC's `Filters`; none for those without a condition.
fn conditions(filters: &[ColumnFilter], props: &[Prop], class: &str) -> Result<Vec<Filters>> {
    let mut parts = Vec::new();
    for f in filters {
        if let Some(w) = condition(f, props, class)? {
            parts.push(from_where(&w).map_err(Error::Query)?);
        }
    }
    Ok(parts)
}

/// `parts` joined with `And`, as a search's `filters` (JSON); `None`
/// without any.
fn joined(mut parts: Vec<Filters>) -> Option<J> {
    let all = match parts.len() {
        0 => return None,
        1 => parts.remove(0),
        _ => Filters {
            operator: Operator::And as i32,
            filters: parts,
            ..Default::default()
        },
    };
    Some(J::parse(&json::to_text(FILTERS, &all)).unwrap_or(J::Null))
}

/// The grid's filters as a search's `filters` (gRPC `Filters` as JSON),
/// each property typed by `types` (a column's name and data type, as the
/// collection's columns show them: `properties.` before a name that is
/// also a vector's). `class`: the collection searched. `None`: no
/// condition. A text's tokenization isn't in a column's type: Weaviate's
/// default (`word`) is assumed, so the caller refuses what depends on it.
pub(crate) fn search_filters(
    filters: &[ColumnFilter],
    types: &[(&str, &str)],
    class: &str,
) -> Result<Option<J>> {
    let props: Vec<Prop> = types
        .iter()
        .map(|(name, ty)| Prop {
            name: name.strip_prefix("properties.").unwrap_or(name).to_string(),
            ty: ty.to_string(),
            tokenization: None,
        })
        .collect();
    Ok(joined(conditions(filters, &props, class)?))
}

impl SearchText<'_> {
    fn sorted(mut self, sort: &[SortKey]) -> Result<String> {
        if self.request.iter().any(|(k, _)| {
            let k = k.to_ascii_lowercase();
            k.starts_with("near")
                || k.starts_with("hybrid")
                || k.starts_with("bm25")
                || k == "after"
        }) {
            return Err(Error::Unsupported(
                "Weaviate no ordena una búsqueda por similitud ni una lectura con cursor: se ordenan las filas cargadas".into(),
            ));
        }
        let props = props(self.head);
        let mut keys = Vec::new();
        for k in sort {
            let path = sort_path(k, &props)?;
            keys.push(J::Obj(vec![
                ("path".into(), J::Arr(vec![text_j(&path)])),
                ("ascending".into(), J::Bool(!k.descending)),
            ]));
        }
        self.set("sortBy", &["sort_by"], J::Arr(keys));
        Ok(self.write())
    }
}

/// What Weaviate sorts `k` by: a property of a type it sorts, or `_id`.
fn sort_path(k: &SortKey, props: &[Prop]) -> Result<String> {
    if k.column == "id" {
        return Ok("_id".into());
    }
    let name = k.column.strip_prefix("properties.").unwrap_or(&k.column);
    match props.iter().find(|p| p.name == name) {
        Some(p)
            if !p.ty.ends_with("[]")
                && matches!(p.base(), "text" | "int" | "number" | "boolean" | "date" | "uuid") =>
        {
            Ok(p.name.clone())
        }
        _ => Err(Error::Unsupported(format!(
            "Weaviate ordena solo por propiedades de texto, números, fechas, booleanos o UUID, y por id: «{}» se ordena en las filas cargadas",
            k.column
        ))),
    }
}

/// The browse with the grid's filters (joined with any it already had):
/// the `SEARCH`'s `filters`, or the `Get`'s `where`.
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    if let Some(s) = SearchText::read(browse) {
        return s.filtered(filters);
    }
    let defs = parse(browse, NO_FILTER)?;
    let field = class_field(&defs, NO_FILTER)?;
    let props = props(browse);
    let class = field.name.clone();
    let mut operands = Vec::new();
    if let Some(old) = field.arg("where") {
        operands.push(
            gql_value(&browse[old.value_start..old.value_end])
                .ok_or_else(|| Error::Unsupported(NO_FILTER.into()))?,
        );
    }
    for f in filters {
        operands.extend(condition(f, &props, &class)?);
    }
    let value = match operands.len() {
        0 => return Ok(browse.to_string()),
        1 => operands.remove(0),
        _ => group("And", operands),
    };
    Ok(set_arg(
        browse,
        field,
        "where",
        &graphql_literal(&value, None),
    ))
}

/// The cell editor's foreign-key list from a collection's browse: sorted
/// by the key (`id`) and, with a search and a label, only the objects whose
/// label is `Like` it (as the grid's "contains" filter: case-insensitive on
/// a word-tokenized text). A search Weaviate can't run on the server is an
/// error the list shows, not "no list on this engine".
pub fn lookup_query(
    browse: &str,
    key_columns: &[String],
    label: Option<&str>,
    search: &str,
) -> Result<String> {
    let mut q = browse.to_string();
    if let (Some(l), false) = (label, search.is_empty()) {
        let contains = ColumnFilter {
            column: l.into(),
            op: FilterOp::Contains,
            values: vec![Value::String(search.into())],
            sql: None,
        };
        q = filtered_browse(&q, &[contains]).map_err(|e| match e {
            Error::Unsupported(_) => Error::Query(format!(
                "Weaviate no busca «{search}» dentro de «{l}» en el servidor: en un texto separado en palabras busca una palabra entera o un pedazo de una, y no busca * ni ?"
            )),
            e => e,
        })?;
    }
    let sort: Vec<SortKey> = key_columns
        .iter()
        .map(|c| SortKey {
            column: c.clone(),
            descending: false,
        })
        .collect();
    match sorted_browse(&q, &sort) {
        Err(Error::Unsupported(_)) => Ok(q),
        sorted => sorted,
    }
}

/// The browse sorted by the grid's columns: the `SEARCH`'s `sortBy`, or
/// the `Get`'s `sort`.
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    if let Some(s) = SearchText::read(query) {
        return s.sorted(sort);
    }
    let defs = parse(query, NO_SORT)?;
    let field = class_field(&defs, NO_SORT)?;
    if [
        "nearVector",
        "nearObject",
        "nearText",
        "hybrid",
        "bm25",
        "after",
    ]
    .iter()
    .any(|a| field.arg(a).is_some())
    {
        return Err(Error::Unsupported(
            "Weaviate no ordena una búsqueda por similitud ni una lectura con cursor: se ordenan las filas cargadas".into(),
        ));
    }
    let props = props(query);
    let mut keys = Vec::new();
    for k in sort {
        let path = sort_path(k, &props)?;
        let order = if k.descending { "desc" } else { "asc" };
        keys.push(format!(
            "{{path: [{}], order: {order}}}",
            J::Str(path).compact()
        ));
    }
    Ok(set_arg(
        query,
        field,
        "sort",
        &format!("[{}]", keys.join(", ")),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::tests::article;
    use crate::collection::{browse, browse_graphql};
    use crate::gql;
    use dbine_driver::FilterOp;
    use serde_json::{json, Value};

    fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
        ColumnFilter {
            column: column.into(),
            op,
            values,
            sql: None,
        }
    }

    #[test]
    fn lookup_query_holds_the_search_once() {
        let author = crate::class::parse(
            &J::parse(
                r#"{"class":"Author","properties":[
                    {"dataType":["text"],"name":"code","tokenization":"field"},
                    {"dataType":["text"],"name":"name","tokenization":"word"}]}"#,
            )
            .unwrap(),
        );
        let b = browse(&author, None, 50);
        let id = ["id".to_string()];
        let q = lookup_query(&b, &id, Some("code"), "a'b\"c\\d;e").unwrap();
        // One JSON string, its quote and backslash escaped.
        assert_eq!(q.matches(r#""*a'b\"c\\d;e*""#).count(), 1, "{q}");
        assert_eq!(q.matches("a'b").count(), 1, "{q}");
        let s = SearchText::read(&q).unwrap();
        assert_eq!(
            s.get("sortBy").unwrap().compact(),
            r#"[{"path":["_id"],"ascending":true}]"#
        );
        // Without a search, or a label, only the order.
        let q = lookup_query(&b, &id, None, "x").unwrap();
        assert!(
            SearchText::read(&q).unwrap().get("filters").is_none(),
            "{q}"
        );
        // Word by word, a search across words can't run on the server: an
        // error to show, not "no lookup here".
        assert!(matches!(
            lookup_query(&b, &id, Some("name"), "a b"),
            Err(Error::Query(_))
        ));
    }

    /// The `where` argument of a filtered browse, without spaces.
    fn where_of(filters: &[ColumnFilter]) -> String {
        let q = filtered_browse(&browse_graphql(&article(), None, 100), filters).unwrap();
        let defs = gql::parse(&q).expect(&q);
        let class = gql::top_field(&defs, "Get").unwrap().fields()[0];
        assert!(class.arg("limit").is_some());
        let w = class.arg("where").expect(&q);
        q[w.value_start..w.value_end].replace(' ', "")
    }

    #[test]
    fn filters_become_a_typed_where() {
        assert_eq!(
            where_of(&[f("title", FilterOp::Eq, vec![json!("uno")])]),
            r#"{path:["title"],operator:Equal,valueText:"uno"}"#
        );
        assert_eq!(
            where_of(&[
                f("n", FilterOp::Ge, vec![json!(3)]),
                f("price", FilterOp::Lt, vec![json!(3)]),
                f("when", FilterOp::Gt, vec![json!("2024-01-31 10:00:00")]),
                f("tags", FilterOp::In, vec![json!("a"), json!("b")]),
                f("n", FilterOp::NotIn, vec![json!("1"), json!(2)]),
                f("title", FilterOp::Ne, vec![json!("x")]),
                f(
                    "id",
                    FilterOp::Eq,
                    vec![json!("00000000-0000-0000-0000-000000000001")]
                ),
            ]),
            concat!(
                r#"{operator:And,operands:["#,
                r#"{path:["n"],operator:GreaterThanEqual,valueInt:3},"#,
                r#"{path:["price"],operator:LessThan,valueNumber:3},"#,
                r#"{path:["when"],operator:GreaterThan,valueDate:"2024-01-31T10:00:00Z"},"#,
                r#"{path:["tags"],operator:ContainsAny,valueText:["a","b"]},"#,
                r#"{path:["n"],operator:ContainsNone,valueInt:[1,2]},"#,
                r#"{path:["title"],operator:NotEqual,valueText:"x"},"#,
                r#"{path:["id"],operator:Equal,valueText:"00000000-0000-0000-0000-000000000001"}"#,
                "]}"
            )
        );
        assert_eq!(
            where_of(&[f("when", FilterOp::Le, vec![json!("2024-01-31")])]),
            r#"{path:["when"],operator:LessThanEqual,valueDate:"2024-01-31T00:00:00Z"}"#
        );
    }

    #[test]
    fn nulls_booleans_and_likes() {
        assert_eq!(
            where_of(&[f("n", FilterOp::IsNull, vec![])]),
            r#"{path:["n"],operator:IsNull,valueBoolean:true}"#
        );
        assert_eq!(
            where_of(&[f("n", FilterOp::NotNull, vec![])]),
            r#"{path:["n"],operator:IsNull,valueBoolean:false}"#
        );
        // A word inside a word-tokenized text; anything in a whole value.
        assert_eq!(
            where_of(&[f("title", FilterOp::Contains, vec![json!("No")])]),
            r#"{path:["title"],operator:Like,valueText:"*no*"}"#
        );
        // `where_of` drops the spaces: the value is "a b*".
        assert_eq!(
            where_of(&[f("tags", FilterOp::StartsWith, vec![json!("a b")])]),
            r#"{path:["tags"],operator:Like,valueText:"ab*"}"#
        );
        assert_eq!(
            where_of(&[f("tags", FilterOp::NotContains, vec![json!("x")])]),
            r#"{operator:Not,operands:[{path:["tags"],operator:Like,valueText:"*x*"}]}"#
        );
        assert_eq!(
            where_of(&[f("tags", FilterOp::EndsWith, vec![json!("z")])]),
            r#"{path:["tags"],operator:Like,valueText:"*z"}"#
        );
        // Booleans, on a collection that has one.
        let c = crate::class::parse(
            &dbine_driver_elasticsearch::json::J::parse(
                r#"{"class":"A","properties":[{"name":"ok","dataType":["boolean"]}]}"#,
            )
            .unwrap(),
        );
        let q = filtered_browse(
            &browse_graphql(&c, None, 5),
            &[
                f("ok", FilterOp::IsTrue, vec![]),
                f("ok", FilterOp::FalseOrNull, vec![]),
            ],
        )
        .unwrap();
        assert!(
            q.replace(' ', "").contains(concat!(
                r#"where:{operator:And,operands:[{path:["ok"],operator:Equal,valueBoolean:true},"#,
                r#"{operator:Or,operands:[{path:["ok"],operator:Equal,valueBoolean:false},{path:["ok"],operator:IsNull,valueBoolean:true}]}]}"#
            )),
            "{q}"
        );
    }

    #[test]
    fn references_filter_by_the_id_they_point_at_both_ways() {
        const A: &str = "00000000-0000-0000-0000-00000000000a";
        const B: &str = "00000000-0000-0000-0000-00000000000b";
        // Rows that reference an object: its id on each target.
        assert_eq!(
            where_of(&[f("by", FilterOp::Eq, vec![json!(A)])]),
            format!(
                r#"{{operator:Or,operands:[{{path:["by","Author","id"],operator:Equal,valueText:"{A}"}},{{path:["by","Editor","id"],operator:Equal,valueText:"{A}"}}]}}"#
            )
        );
        assert_eq!(
            where_of(&[f("by", FilterOp::In, vec![json!(A), json!(B)])]),
            format!(
                r#"{{operator:Or,operands:[{{path:["by","Author","id"],operator:ContainsAny,valueText:["{A}","{B}"]}},{{path:["by","Editor","id"],operator:ContainsAny,valueText:["{A}","{B}"]}}]}}"#
            )
        );
        // The referenced object: a reference cell's beacons, of this
        // collection only.
        let cell = json!([
            {"beacon": format!("weaviate://localhost/Article/{A}")},
            {"beacon": format!("weaviate://localhost/Other/{B}")}
        ]);
        assert_eq!(
            where_of(&[f("id", FilterOp::Eq, vec![cell.clone()])]),
            format!(r#"{{path:["id"],operator:Equal,valueText:"{A}"}}"#)
        );
        assert_eq!(
            where_of(&[f("id", FilterOp::Eq, vec![json!(cell.to_string())])]),
            format!(r#"{{path:["id"],operator:Equal,valueText:"{A}"}}"#)
        );
        let both = json!([
            {"beacon": format!("weaviate://localhost/Article/{A}")},
            {"beacon": format!("weaviate://localhost/{B}")}
        ]);
        assert_eq!(
            where_of(&[f("id", FilterOp::Eq, vec![both])]),
            format!(r#"{{path:["id"],operator:ContainsAny,valueText:["{A}","{B}"]}}"#)
        );
        assert_eq!(
            where_of(&[f(
                "by",
                FilterOp::Eq,
                vec![json!(format!("weaviate://localhost/Author/{B}"))]
            )]),
            format!(
                r#"{{operator:Or,operands:[{{path:["by","Author","id"],operator:Equal,valueText:"{B}"}},{{path:["by","Editor","id"],operator:Equal,valueText:"{B}"}}]}}"#
            )
        );
    }

    #[test]
    fn what_weaviate_cant_filter_is_refused_with_the_reason() {
        let b = browse_graphql(&article(), None, 100);
        for (col, op, v) in [
            ("title", FilterOp::StartsWith, vec![json!("un")]),
            ("title", FilterOp::Contains, vec![json!("uno dos")]),
            ("title", FilterOp::Contains, vec![json!("a*b")]),
            ("title", FilterOp::IsEmpty, vec![]),
            ("geo", FilterOp::Eq, vec![json!("x")]),
            ("by", FilterOp::Eq, vec![json!("x")]),
            ("meta", FilterOp::IsNull, vec![]),
            ("text", FilterOp::NotNull, vec![]),
            ("nope", FilterOp::Eq, vec![json!(1)]),
            ("n", FilterOp::Contains, vec![json!(1)]),
            ("id", FilterOp::Gt, vec![json!("x")]),
        ] {
            let e = filtered_browse(&b, &[f(col, op, v)]).unwrap_err();
            assert!(matches!(e, Error::Unsupported(_)), "{col} {op:?}: {e:?}");
        }
        let sql = ColumnFilter {
            column: "n".into(),
            op: FilterOp::Sql,
            values: vec![],
            sql: Some("n > 1".into()),
        };
        assert!(matches!(
            filtered_browse(&b, &[sql]),
            Err(Error::Unsupported(_))
        ));
        // A value that isn't the property's type is the user's to fix.
        assert!(matches!(
            filtered_browse(&b, &[f("n", FilterOp::Eq, vec![json!("abc")])]),
            Err(Error::Query(_))
        ));
        assert!(matches!(
            filtered_browse(&b, &[f("n", FilterOp::In, vec![])]),
            Err(Error::Query(_))
        ));
        // The browse of a collection DBine didn't know: REST, not filtered.
        assert!(matches!(
            filtered_browse(
                "GET /v1/objects?class=A&limit=10&include=vector",
                &[f("n", FilterOp::Eq, vec![json!(1)])]
            ),
            Err(Error::Unsupported(_))
        ));
        assert_eq!(filtered_browse(&b, &[]).unwrap(), b);
    }

    #[test]
    fn a_where_already_there_is_kept() {
        let b = browse_graphql(&article(), None, 100);
        let once = filtered_browse(&b, &[f("n", FilterOp::Eq, vec![json!(1)])]).unwrap();
        let twice = filtered_browse(&once, &[f("price", FilterOp::Gt, vec![json!(2.5)])]).unwrap();
        let defs = gql::parse(&twice).unwrap();
        let class = gql::top_field(&defs, "Get").unwrap().fields()[0];
        let w = class.arg("where").unwrap();
        assert_eq!(
            twice[w.value_start..w.value_end].replace(' ', ""),
            r#"{operator:And,operands:[{path:["n"],operator:Equal,valueInt:1},{path:["price"],operator:GreaterThan,valueNumber:2.5}]}"#
        );
        // The comments with the types stay, for the next filter.
        assert!(twice.contains("n # int"), "{twice}");
    }

    fn key(column: &str, descending: bool) -> SortKey {
        SortKey {
            column: column.into(),
            descending,
        }
    }

    #[test]
    fn sort_is_weaviates_sort_argument() {
        let b = browse_graphql(&article(), None, 100);
        let filtered = filtered_browse(&b, &[f("n", FilterOp::NotNull, vec![])]).unwrap();
        let out = sorted_browse(&filtered, &[key("price", true), key("id", false)]).unwrap();
        let defs = gql::parse(&out).unwrap();
        let class = gql::top_field(&defs, "Get").unwrap().fields()[0];
        assert!(class.arg("where").is_some());
        let s = class.arg("sort").unwrap();
        assert_eq!(
            out[s.value_start..s.value_end].replace(' ', ""),
            r#"[{path:["price"],order:desc},{path:["_id"],order:asc}]"#
        );
        // Sorting again replaces the sort.
        let again = sorted_browse(&out, &[key("title", false)]).unwrap();
        let defs = gql::parse(&again).unwrap();
        let class = gql::top_field(&defs, "Get").unwrap().fields()[0];
        let s = class.arg("sort").unwrap();
        assert_eq!(
            again[s.value_start..s.value_end].replace(' ', ""),
            r#"[{path:["title"],order:asc}]"#
        );
        for col in ["geo", "meta", "by", "text", "tags", "nope"] {
            assert!(
                matches!(
                    sorted_browse(&b, &[key(col, false)]),
                    Err(Error::Unsupported(_))
                ),
                "{col}"
            );
        }
        assert_eq!(sorted_browse(&b, &[]).unwrap(), b);
    }

    /// The `filters` of a filtered `SEARCH` browse, as JSON.
    fn search_filters(filters: &[ColumnFilter]) -> String {
        let q = filtered_browse(&browse(&article(), None, 100), filters).unwrap();
        let s = SearchText::read(&q).expect(&q);
        // The types stay above it, for the next filter.
        assert!(q.starts_with("# title: text (word)\n"), "{q}");
        assert_eq!(s.get("limit").and_then(J::as_u64), Some(100));
        s.get("filters").expect(&q).compact()
    }

    #[test]
    fn the_search_browse_takes_the_filters_as_grpc_filters() {
        assert_eq!(
            search_filters(&[f("title", FilterOp::Eq, vec![json!("uno")])]),
            r#"{"operator":"OPERATOR_EQUAL","valueText":"uno","target":{"property":"title"}}"#
        );
        assert_eq!(
            search_filters(&[
                f("n", FilterOp::Ge, vec![json!(3)]),
                f("price", FilterOp::Lt, vec![json!(2.5)]),
                f("when", FilterOp::Gt, vec![json!("2024-01-31 10:00:00")]),
                f("tags", FilterOp::In, vec![json!("a"), json!("b")]),
                f(
                    "id",
                    FilterOp::Eq,
                    vec![json!("00000000-0000-0000-0000-000000000001")]
                ),
                f("n", FilterOp::IsNull, vec![]),
            ]),
            concat!(
                r#"{"operator":"OPERATOR_AND","filters":["#,
                r#"{"operator":"OPERATOR_GREATER_THAN_EQUAL","valueInt":"3","target":{"property":"n"}},"#,
                r#"{"operator":"OPERATOR_LESS_THAN","valueNumber":2.5,"target":{"property":"price"}},"#,
                r#"{"operator":"OPERATOR_GREATER_THAN","valueText":"2024-01-31T10:00:00Z","target":{"property":"when"}},"#,
                r#"{"operator":"OPERATOR_CONTAINS_ANY","valueTextArray":{"values":["a","b"]},"target":{"property":"tags"}},"#,
                r#"{"operator":"OPERATOR_EQUAL","valueText":"00000000-0000-0000-0000-000000000001","target":{"property":"_id"}},"#,
                r#"{"operator":"OPERATOR_IS_NULL","valueBoolean":true,"target":{"property":"n"}}]}"#
            )
        );
        // A reference, by the id it points at on each target collection.
        const A: &str = "00000000-0000-0000-0000-00000000000a";
        assert_eq!(
            search_filters(&[f("by", FilterOp::Eq, vec![json!(A)])]),
            format!(
                r#"{{"operator":"OPERATOR_OR","filters":[{{"operator":"OPERATOR_EQUAL","valueText":"{A}","target":{{"multiTarget":{{"on":"by","target":{{"property":"_id"}},"targetCollection":"Author"}}}}}},{{"operator":"OPERATOR_EQUAL","valueText":"{A}","target":{{"multiTarget":{{"on":"by","target":{{"property":"_id"}},"targetCollection":"Editor"}}}}}}]}}"#
            )
        );
        // What it can't filter, refused as in GraphQL.
        let b = browse(&article(), None, 100);
        for (col, op) in [
            ("geo", FilterOp::Eq),
            ("title", FilterOp::IsEmpty),
            ("nope", FilterOp::Eq),
        ] {
            assert!(
                matches!(
                    filtered_browse(&b, &[f(col, op, vec![json!("x")])]),
                    Err(Error::Unsupported(_))
                ),
                "{col}"
            );
        }
    }

    #[test]
    fn a_search_keeps_its_own_filter_and_takes_a_sort() {
        let b = browse(&article(), Some("acme"), 10);
        let once = filtered_browse(&b, &[f("n", FilterOp::Eq, vec![json!(1)])]).unwrap();
        let twice = filtered_browse(&once, &[f("price", FilterOp::Gt, vec![json!(2)])]).unwrap();
        let s = SearchText::read(&twice).unwrap();
        assert_eq!(s.get("tenant").and_then(J::as_str), Some("acme"));
        assert_eq!(
            s.get("filters").unwrap().compact(),
            concat!(
                r#"{"operator":"OPERATOR_AND","filters":["#,
                r#"{"operator":"OPERATOR_EQUAL","valueInt":"1","target":{"property":"n"}},"#,
                r#"{"operator":"OPERATOR_GREATER_THAN","valueNumber":2.0,"target":{"property":"price"}}]}"#
            )
        );
        let sorted = sorted_browse(&twice, &[key("price", true), key("id", false)]).unwrap();
        let s = SearchText::read(&sorted).unwrap();
        assert!(s.get("filters").is_some());
        assert_eq!(
            s.get("sortBy").unwrap().compact(),
            r#"[{"path":["price"],"ascending":false},{"path":["_id"],"ascending":true}]"#
        );
        // Again: in place of the one it had (and of `sort_by`).
        let again =
            sorted_browse(&sorted.replace("sortBy", "sort_by"), &[key("title", false)]).unwrap();
        let s = SearchText::read(&again).unwrap();
        assert!(s.get("sort_by").is_none());
        assert_eq!(
            s.get("sortBy").unwrap().compact(),
            r#"[{"path":["title"],"ascending":true}]"#
        );
        // The console reads it back as Weaviate's request.
        let crate::console::Unit::Search(body) =
            &crate::console::parse_located(&again).unwrap()[0].unit
        else {
            panic!("{again}")
        };
        let req: crate::grpc::proto::SearchRequest =
            crate::grpc::json::parse(crate::grpc::json::SEARCH_REQUEST, body).unwrap();
        assert_eq!(req.sort_by.len(), 1);
        assert_eq!(req.tenant, "acme");
        // A similarity search isn't sorted.
        let near = b.replace(
            "\"limit\": 10,",
            "\"limit\": 10, \"nearVector\": {\"vector\": [1]},",
        );
        assert!(matches!(
            sorted_browse(&near, &[key("n", false)]),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            sorted_browse(&b, &[key("geo", false)]),
            Err(Error::Unsupported(_))
        ));
    }
}
