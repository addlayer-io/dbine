//! The data grid's column filters and sort on the browse query (a GraphQL
//! `Get` of every property, see `collection::browse`).
//!
//! - **Filters** become the `where` argument, one operand per column
//!   joined with `And`. Weaviate types each value by the property's data
//!   type (`valueText`, `valueInt`, `valueNumber`, `valueBoolean`,
//!   `valueDate`), which the browse says in a comment after each property.
//!   `id` filters by `path: ["id"]`. "Contains", "starts with" and "ends
//!   with" are `Like` with `*`: Weaviate matches it against each word of
//!   the text as the property tokenizes it, so the three work on a whole
//!   value (`field` tokenization), and "contains" also on words when what is
//!   sought is one word. Weaviate doesn't index empty texts, so "is empty"
//!   is refused, and so are SQL conditions and properties it can't filter
//!   (geo coordinates, phone numbers, blobs, objects, references, vectors):
//!   the grid filters the rows it loaded.
//! - **References** filter by the id they point at, which is how the grid
//!   jumps along them (they're foreign keys to the target's `id`, see
//!   `deps`): a reference column by `path: [<property>, <Target>, "id"]` on
//!   each collection it points at, and `id` by a reference cell's beacons
//!   (those that name this collection).
//! - **Sort** is the `sort` argument, by one or more properties (`_id` for
//!   the id) of a type Weaviate sorts.

use crate::gql;
use dbine_driver::{ColumnFilter, Error, FilterOp, Result, SortKey};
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

/// The properties the browse's comments name: `name … # type (tokenization)`.
fn props(browse: &str) -> Vec<Prop> {
    browse
        .lines()
        .filter_map(|l| {
            let (field, comment) = l.split_once(" # ")?;
            let name: String = field
                .trim()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if name.is_empty() {
                return None;
            }
            let comment = comment.trim();
            let (ty, tokenization) =
                match comment.strip_suffix(')').and_then(|c| c.split_once(" (")) {
                    Some((t, k)) => (t.to_string(), Some(k.to_string())),
                    None => (comment.to_string(), None),
                };
            Some(Prop {
                name,
                ty,
                tokenization,
            })
        })
        .collect()
}

/// The browse's collection field, parsed: what the filters and the sort go
/// on.
fn class_field<'a>(defs: &'a [gql::Definition], what: &str) -> Result<&'a gql::Field> {
    gql::top_field(defs, "Get")
        .and_then(|g| g.fields().into_iter().next())
        .ok_or_else(|| {
            Error::Unsupported(format!(
                "no se pudo agregar {what} a la consulta de este objeto: se aplica en la grilla"
            ))
        })
}

fn parse(browse: &str, what: &str) -> Result<Vec<gql::Definition>> {
    gql::parse(browse).map_err(|_| {
        Error::Unsupported(format!(
            "no se pudo agregar {what} a la consulta de este objeto: se aplica en la grilla"
        ))
    })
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

fn lit(s: &str) -> String {
    crate::collection::gql_string(s)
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

/// The `value…` key and the literal of `v` for a property of type `base`.
fn typed(column: &str, base: &str, v: &Value) -> Result<(&'static str, String)> {
    let bad = |want: &str| {
        Error::Query(format!(
            "«{column}» es {base}: «{}» no es {want}.",
            match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            }
        ))
    };
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    Ok(match base {
        "text" | "uuid" | "id" => ("valueText", lit(&text(v))),
        "int" => {
            let n = match v {
                Value::Number(n) => n.as_i64(),
                Value::String(s) => s.trim().parse::<i64>().ok(),
                _ => None,
            };
            ("valueInt", n.ok_or_else(|| bad("un entero"))?.to_string())
        }
        "number" => {
            let n = match v {
                Value::Number(n) => n.as_f64(),
                Value::String(s) => s.trim().parse::<f64>().ok(),
                _ => None,
            }
            .filter(|n| n.is_finite())
            .ok_or_else(|| bad("un número"))?;
            (
                "valueNumber",
                serde_json::Number::from_f64(n).map_or_else(
                    || n.to_string(),
                    |x| {
                        if n.fract() == 0.0 && n.abs() < 9e15 {
                            (n as i64).to_string()
                        } else {
                            x.to_string()
                        }
                    },
                ),
            )
        }
        "boolean" => {
            let b = match v {
                Value::Bool(b) => Some(*b),
                Value::String(s) => s.trim().parse::<bool>().ok(),
                _ => None,
            };
            (
                "valueBoolean",
                b.ok_or_else(|| bad("true ni false"))?.to_string(),
            )
        }
        "date" => (
            "valueDate",
            lit(&rfc3339(&text(v)).ok_or_else(|| bad("una fecha"))?),
        ),
        _ => {
            return Err(Error::Unsupported(format!(
                "Weaviate no filtra «{column}» ({base}) por valor: el filtro se aplica en la grilla"
            )))
        }
    })
}

fn operand(path: &str, op: &str, key: &str, value: &str) -> String {
    format!("{{path: [{}], operator: {op}, {key}: {value}}}", lit(path))
}

fn group(op: &str, items: &[String]) -> String {
    format!("{{operator: {op}, operands: [{}]}}", items.join(", "))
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
fn like(f: &ColumnFilter, p: &Prop, prefix: &str, suffix: &str) -> Result<String> {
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
        &p.name,
        "Like",
        "valueText",
        &lit(&format!("{prefix}{needle}{suffix}")),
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
fn reference_condition(f: &ColumnFilter, p: &Prop) -> Result<String> {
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
        (FilterOp::Eq, [one]) => ("Equal", lit(one)),
        (FilterOp::Eq | FilterOp::In, _) => (
            "ContainsAny",
            format!("[{}]", ids.iter().map(|i| lit(i)).collect::<Vec<_>>().join(", ")),
        ),
        _ => {
            return Err(Error::Unsupported(format!(
                "Weaviate filtra la referencia «{}» solo por los ids a los que apunta: el filtro se aplica en la grilla",
                f.column
            )))
        }
    };
    let targets: Vec<String> =
        p.ty.split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| {
                format!(
                    "{{path: [{}, {}, \"id\"], operator: {op}, valueText: {value}}}",
                    lit(&p.name),
                    lit(t)
                )
            })
            .collect();
    Ok(match targets.as_slice() {
        [one] => one.clone(),
        many => group("Or", many),
    })
}

/// One column's filter as a `where` operand; `None`: no condition.
/// `class`: the browsed collection.
fn condition(f: &ColumnFilter, props: &[Prop], class: &str) -> Result<Option<String>> {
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
    let sql =
        || Error::Unsupported("Weaviate no toma condiciones SQL: se filtran en la grilla".into());
    let cmp = |op: &str| -> Result<String> {
        if !matches!(base, "text" | "int" | "number" | "date") || p.ty.ends_with("[]") {
            return Err(Error::Unsupported(format!(
                "Weaviate compara con mayor y menor solo textos, números y fechas: el filtro de «{}» se aplica en la grilla",
                f.column
            )));
        }
        let (k, v) = typed(&f.column, base, first(f)?)?;
        Ok(operand(&p.name, op, k, &v))
    };
    let eq = |v: &Value, op: &str| -> Result<String> {
        let (k, v) = typed(&f.column, base, v)?;
        Ok(operand(&p.name, op, k, &v))
    };
    let list = |op: &str| -> Result<String> {
        let mut key = "valueText";
        let mut lits = Vec::new();
        for v in values(f)? {
            let (k, l) = typed(&f.column, base, v)?;
            key = k;
            lits.push(l);
        }
        Ok(operand(&p.name, op, key, &format!("[{}]", lits.join(", "))))
    };
    let is_null = |yes: bool| operand(&p.name, "IsNull", "valueBoolean", &yes.to_string());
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
                [one] => operand("id", "Equal", "valueText", &lit(one)),
                many => operand(
                    "id",
                    "ContainsAny",
                    "valueText",
                    &format!(
                        "[{}]",
                        many.iter().map(|i| lit(i)).collect::<Vec<_>>().join(", ")
                    ),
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
        FilterOp::NotContains if is_text => group("Not", &[like(f, p, "*", "*")?]),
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
        FilterOp::TrueOrNull => group("Or", &[eq(&Value::Bool(true), "Equal")?, is_null(true)]),
        FilterOp::FalseOrNull => group("Or", &[eq(&Value::Bool(false), "Equal")?, is_null(true)]),
        FilterOp::Sql | FilterOp::SqlRight => return Err(sql()),
    }))
}

/// The browse query with the grid's filters as its `where` (joined with
/// one it already had).
pub fn filtered_browse(browse: &str, filters: &[ColumnFilter]) -> Result<String> {
    if filters.is_empty() {
        return Ok(browse.to_string());
    }
    let defs = parse(browse, "el filtro")?;
    let field = class_field(&defs, "el filtro")?;
    let props = props(browse);
    let class = field.name.clone();
    let mut operands = Vec::new();
    if let Some(old) = field.arg("where") {
        operands.push(browse[old.value_start..old.value_end].to_string());
    }
    for f in filters {
        operands.extend(condition(f, &props, &class)?);
    }
    let value = match operands.as_slice() {
        [] => return Ok(browse.to_string()),
        [one] => one.clone(),
        many => group("And", many),
    };
    Ok(set_arg(browse, field, "where", &value))
}

/// The browse query sorted by the grid's columns.
pub fn sorted_browse(query: &str, sort: &[SortKey]) -> Result<String> {
    if sort.is_empty() {
        return Ok(query.to_string());
    }
    let defs = parse(query, "el orden")?;
    let field = class_field(&defs, "el orden")?;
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
        let path = if k.column == "id" {
            "_id".to_string()
        } else {
            let name = k.column.strip_prefix("properties.").unwrap_or(&k.column);
            let p = props.iter().find(|p| p.name == name);
            match p {
                Some(p)
                    if !p.ty.ends_with("[]")
                        && matches!(p.base(), "text" | "int" | "number" | "boolean" | "date" | "uuid") =>
                {
                    p.name.clone()
                }
                _ => {
                    return Err(Error::Unsupported(format!(
                        "Weaviate ordena solo por propiedades de texto, números, fechas, booleanos o UUID, y por id: «{}» se ordena en las filas cargadas",
                        k.column
                    )))
                }
            }
        };
        let order = if k.descending { "desc" } else { "asc" };
        keys.push(format!("{{path: [{}], order: {order}}}", lit(&path)));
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
    use crate::collection::browse;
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

    /// The `where` argument of a filtered browse, without spaces.
    fn where_of(filters: &[ColumnFilter]) -> String {
        let q = filtered_browse(&browse(&article(), None, 100), filters).unwrap();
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
            &browse(&c, None, 5),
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
        let b = browse(&article(), None, 100);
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
        let b = browse(&article(), None, 100);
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
        let b = browse(&article(), None, 100);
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
}
