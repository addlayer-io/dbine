//! Filters: Weaviate's `where` (as GraphQL writes it, `{path: ["n"],
//! operator: GreaterThan, valueInt: 3}`, or as REST's JSON does,
//! `{"path": ["n"], "operator": "GreaterThan", "valueInt": 3}`) and gRPC's
//! `Filters` (proto3 JSON: `{"operator": "OPERATOR_GREATER_THAN",
//! "target": {"property": "n"}, "valueInt": 3}`), all read as the
//! `Filters` the reads send over gRPC.
//!
//! Reads with a filter (`ReadSpec::filter`: transfers, subsets) page by
//! keyset on the id. Weaviate's cursor (`after`) takes no filter, and a
//! filter with a sort doesn't sort globally: Weaviate takes the first
//! `limit` objects that pass the filter (in its own order) and sorts only
//! those (checked against 1.41), so "the filter AND id greater than the
//! last id, sorted by `_id`" skips objects. Each page is two searches
//! instead: the cursor gives the next [`crate::transfer::PAGE`] ids (ids
//! only), and one search brings the objects among them that pass the filter
//! (the filter AND `_id` among those ids). Every object is looked at once,
//! in id order, and no `QUERY_MAXIMUM_RESULTS` cap applies (that one limits
//! offsets).
//!
//! A `where`'s `path` is a property (`id` is the object's id, `_id` for
//! gRPC), or a reference, the collection it points to and a property of
//! that one (`["by", "Author", "name"]`), as deep as references go.
//! Values: `valueText`, `valueString` and `valueDate` (RFC 3339) are
//! text, `valueInt`, `valueNumber` and `valueBoolean` their types, each one
//! or a list (for `ContainsAny`, `ContainsAll`, `ContainsNone`), and
//! `valueGeoRange` a circle (`WithinGeoRange`).

use crate::gql::{self, Tok};
use crate::grpc::json::{self, FILTERS};
use crate::grpc::proto::{
    self as pb, filter_target, filters::Operator, filters::TestValue, FilterTarget, Filters,
};
use dbine_driver::{Error, Result};
use dbine_driver_elasticsearch::json::J;

/// A JSON `where` as a GraphQL literal: keys bare, `operator` an enum.
pub fn graphql_literal(j: &J, key: Option<&str>) -> String {
    match j {
        J::Obj(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, v)| format!("{k}: {}", graphql_literal(v, Some(k))))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        J::Arr(a) => format!(
            "[{}]",
            a.iter()
                .map(|v| graphql_literal(v, key.filter(|k| *k != "operands")))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        J::Str(s) if key == Some("operator") => s.clone(),
        other => other.compact(),
    }
}

/// A GraphQL value written in `text` (an object, a list, a string, a
/// number, `true`, `null`, an enum value as its name) as JSON; `None` when
/// it isn't exactly one value.
pub fn gql_value(text: &str) -> Option<J> {
    let toks = gql::lex(text).ok()?;
    let mut i = 0;
    let v = read_value(&toks, &mut i, 0)?;
    (i == toks.len()).then_some(v)
}

fn read_value(t: &[gql::Token], i: &mut usize, depth: usize) -> Option<J> {
    if depth > 64 {
        return None;
    }
    let tok = &t.get(*i)?.tok;
    *i += 1;
    Some(match tok {
        Tok::Str(s) => J::Str(s.clone()),
        Tok::Num(n) => J::Num(n.parse().ok()?),
        Tok::Name(n) => match n.as_str() {
            "true" => J::Bool(true),
            "false" => J::Bool(false),
            "null" => J::Null,
            other => J::Str(other.to_string()),
        },
        Tok::Punct('[') => {
            let mut items = Vec::new();
            while t.get(*i)?.tok != Tok::Punct(']') {
                items.push(read_value(t, i, depth + 1)?);
            }
            *i += 1;
            J::Arr(items)
        }
        Tok::Punct('{') => {
            let mut o = Vec::new();
            while t.get(*i)?.tok != Tok::Punct('}') {
                let Tok::Name(k) = &t.get(*i)?.tok else {
                    return None;
                };
                *i += 1;
                if t.get(*i)?.tok != Tok::Punct(':') {
                    return None;
                }
                *i += 1;
                o.push((k.clone(), read_value(t, i, depth + 1)?));
            }
            *i += 1;
            J::Obj(o)
        }
        _ => return None,
    })
}

/// `where`'s operators and gRPC's.
const OPERATORS: &[(&str, Operator)] = &[
    ("Equal", Operator::Equal),
    ("NotEqual", Operator::NotEqual),
    ("GreaterThan", Operator::GreaterThan),
    ("GreaterThanEqual", Operator::GreaterThanEqual),
    ("LessThan", Operator::LessThan),
    ("LessThanEqual", Operator::LessThanEqual),
    ("And", Operator::And),
    ("Or", Operator::Or),
    ("Not", Operator::Not),
    ("WithinGeoRange", Operator::WithinGeoRange),
    ("Like", Operator::Like),
    ("IsNull", Operator::IsNull),
    ("ContainsAny", Operator::ContainsAny),
    ("ContainsAll", Operator::ContainsAll),
    ("ContainsNone", Operator::ContainsNone),
];

/// A property's name as gRPC filters take it: the object's id is `_id`.
fn prop_target(name: &str) -> FilterTarget {
    let name = if name == "id" { "_id" } else { name };
    FilterTarget {
        target: Some(filter_target::Target::Property(name.to_string())),
    }
}

/// A `where` path as gRPC's target: a property, or a reference, its
/// collection and what follows in that one.
fn target_of(path: &[String]) -> std::result::Result<FilterTarget, String> {
    match path {
        [one] => Ok(prop_target(one)),
        [on, collection, rest @ ..] if !rest.is_empty() => Ok(FilterTarget {
            target: Some(filter_target::Target::MultiTarget(Box::new(
                pb::FilterReferenceMultiTarget {
                    on: on.clone(),
                    target_collection: collection.clone(),
                    target: Some(Box::new(target_of(rest)?)),
                },
            ))),
        }),
        _ => Err(format!(
            "El path {} no es válido: tiene que nombrar una propiedad, o una referencia seguida de la colección a la que apunta y de una propiedad de esa colección.",
            J::Arr(path.iter().map(|p| J::Str(p.clone())).collect()).compact()
        )),
    }
}

fn number(j: &J) -> Option<f64> {
    match j {
        J::Num(n) => n.as_f64(),
        _ => None,
    }
}

fn integer(j: &J) -> Option<i64> {
    match j {
        J::Num(n) => n.as_i64(),
        J::Str(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// A `where`'s value (its key and its JSON) as gRPC's.
fn test_value(key: &str, v: &J) -> std::result::Result<TestValue, String> {
    let shown = v.compact();
    // What each key takes, in its own sentence.
    let not_text = || format!("{key} lleva un texto o una lista de textos, no {shown}.");
    let not_int = || format!("valueInt lleva un entero o una lista de enteros, no {shown}.");
    let not_number = || format!("valueNumber lleva un número o una lista de números, no {shown}.");
    let not_bool = || format!("valueBoolean lleva true, false o una lista de ellos, no {shown}.");
    let not_geo = || {
        format!(
            "valueGeoRange lleva {{geoCoordinates: {{latitude, longitude}}, distance: {{max}}}}, no {shown}."
        )
    };
    let list = |v: &J| v.as_arr().map(<[J]>::to_vec);
    Ok(match key {
        "valueText" | "valueString" | "valueDate" => match v {
            J::Str(s) => TestValue::ValueText(s.clone()),
            J::Arr(a) => TestValue::ValueTextArray(pb::TextArray {
                values: a
                    .iter()
                    .map(|x| x.as_str().map(str::to_string))
                    .collect::<Option<_>>()
                    .ok_or_else(not_text)?,
            }),
            _ => return Err(not_text()),
        },
        "valueInt" => match list(v) {
            Some(a) => TestValue::ValueIntArray(pb::IntArray {
                values: a
                    .iter()
                    .map(integer)
                    .collect::<Option<_>>()
                    .ok_or_else(not_int)?,
            }),
            None => TestValue::ValueInt(integer(v).ok_or_else(not_int)?),
        },
        "valueNumber" => match list(v) {
            Some(a) => TestValue::ValueNumberArray(pb::NumberArray {
                values: a
                    .iter()
                    .map(number)
                    .collect::<Option<_>>()
                    .ok_or_else(not_number)?,
            }),
            None => TestValue::ValueNumber(number(v).ok_or_else(not_number)?),
        },
        "valueBoolean" => match v {
            J::Bool(b) => TestValue::ValueBoolean(*b),
            J::Arr(a) => TestValue::ValueBooleanArray(pb::BooleanArray {
                values: a
                    .iter()
                    .map(J::as_bool)
                    .collect::<Option<_>>()
                    .ok_or_else(not_bool)?,
            }),
            _ => return Err(not_bool()),
        },
        "valueGeoRange" => {
            let at = |p: &[&str]| v.at(p).and_then(number).map(|x| x as f32);
            TestValue::ValueGeo(pb::GeoCoordinatesFilter {
                latitude: at(&["geoCoordinates", "latitude"]).ok_or_else(not_geo)?,
                longitude: at(&["geoCoordinates", "longitude"]).ok_or_else(not_geo)?,
                distance: at(&["distance", "max"]).ok_or_else(not_geo)?,
            })
        }
        other => return Err(format!("Weaviate no tiene {other} en un where.")),
    })
}

/// A `where` (REST's JSON, or a GraphQL value read as JSON) as gRPC's
/// `Filters`.
pub fn from_where(w: &J) -> std::result::Result<Filters, String> {
    let Some(o) = w.as_obj() else {
        return Err("Un where es un objeto JSON.".into());
    };
    let mut f = Filters::default();
    let mut path: Option<Vec<String>> = None;
    for (k, v) in o {
        match k.as_str() {
            "operator" => {
                let name = v.as_str().unwrap_or_default();
                let op = OPERATORS
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, o)| *o)
                    .ok_or_else(|| format!("Weaviate no tiene el operador {}.", v.compact()))?;
                f.operator = op as i32;
            }
            "operands" => {
                for x in v
                    .as_arr()
                    .ok_or("operands lleva una lista de condiciones.")?
                {
                    f.filters.push(from_where(x)?);
                }
            }
            "path" => {
                let p = match v {
                    J::Str(s) => vec![s.clone()],
                    J::Arr(a) => a
                        .iter()
                        .map(|x| x.as_str().map(str::to_string))
                        .collect::<Option<Vec<_>>>()
                        .ok_or("path lleva una lista de nombres.")?,
                    _ => return Err("path lleva una lista de nombres.".into()),
                };
                path = Some(p);
            }
            key => f.test_value = Some(test_value(key, v)?),
        }
    }
    if f.operator == 0 {
        return Err("Al where le falta su operator.".into());
    }
    if let Some(p) = path {
        f.target = Some(target_of(&p)?);
    }
    Ok(f)
}

/// Whether a JSON filter is gRPC's own (proto3 JSON): an operator by its
/// enum name or number, a `target`, or values only gRPC has.
fn is_grpc_json(j: &J) -> bool {
    let Some(o) = j.as_obj() else {
        return false;
    };
    o.iter().any(|(k, v)| match k.as_str() {
        "operator" => {
            matches!(v, J::Num(_)) || v.as_str().is_some_and(|s| s.starts_with("OPERATOR_"))
        }
        "target" | "filters" | "on" | "value_text" | "value_int" => true,
        k => k.ends_with("Array") || k.ends_with("_array") || k == "valueGeo" || k == "value_geo",
    })
}

/// The user's filter as gRPC's `Filters`, checked: a `where` as GraphQL or
/// REST writes it (`where:` in front or not), or gRPC's own as JSON.
pub fn where_of(text: &str) -> Result<Filters> {
    let t = text.trim();
    let t = t.strip_prefix("where:").map(str::trim).unwrap_or(t);
    // What it is, then why, each a sentence on its own line.
    let bad = |why: &str| {
        let head = format!(
            "El filtro «{}» no es un where de Weaviate: escribilo como en GraphQL, por ejemplo {{path: [\"n\"], operator: GreaterThan, valueInt: 3}}, o como un Filters de gRPC.",
            dbine_driver_elasticsearch::http::clip(text.trim(), 120)
        );
        Error::Query([head.as_str(), why].join("\n"))
    };
    let parsed = match J::parse(t) {
        Ok(j) => j,
        Err(_) => gql_value(t)
            .ok_or_else(|| bad("No se puede leer como un valor de GraphQL ni como JSON."))?,
    };
    if !matches!(parsed, J::Obj(_)) {
        return Err(bad("Un where es un objeto JSON."));
    }
    if is_grpc_json(&parsed) {
        return json::parse::<Filters>(FILTERS, &parsed.compact()).map_err(|e| bad(&e.message));
    }
    from_where(&parsed).map_err(|e| bad(&e))
}

/// `a` and `b`, both.
pub fn and(a: Filters, b: Filters) -> Filters {
    Filters {
        operator: Operator::And as i32,
        filters: vec![a, b],
        ..Default::default()
    }
}

/// `a` or `b`, either. An `a` that is already an `Or` takes `b` in.
pub fn or(a: Filters, b: Filters) -> Filters {
    if a.operator == Operator::Or as i32 {
        let mut a = a;
        a.filters.push(b);
        return a;
    }
    Filters {
        operator: Operator::Or as i32,
        filters: vec![a, b],
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grpc(text: &str) -> String {
        json::to_text(FILTERS, &where_of(text).unwrap())
    }

    #[test]
    fn the_users_where_in_graphql_json_or_grpc() {
        let want =
            r#"{"operator":"OPERATOR_GREATER_THAN","valueInt":"3","target":{"property":"n"}}"#;
        assert_eq!(
            grpc(r#"{path: ["n"], operator: GreaterThan, valueInt: 3}"#),
            want
        );
        assert_eq!(
            grpc(r#"  where: {path: ["n"], operator: GreaterThan, valueInt: 3} "#),
            want
        );
        assert_eq!(
            grpc(r#"{"path":["n"],"operator":"GreaterThan","valueInt":3}"#),
            want
        );
        assert_eq!(grpc(want), want);
        assert_eq!(
            grpc(
                r#"{operator: And, operands: [{path: ["n"], operator: GreaterThan, valueInt: 3}, {path: ["title"], operator: Like, valueText: "a*"}]}"#
            ),
            concat!(
                r#"{"operator":"OPERATOR_AND","filters":["#,
                r#"{"operator":"OPERATOR_GREATER_THAN","valueInt":"3","target":{"property":"n"}},"#,
                r#"{"operator":"OPERATOR_LIKE","valueText":"a*","target":{"property":"title"}}]}"#
            )
        );
        // The id, lists, dates, a reference's collection, a circle.
        assert_eq!(
            grpc(r#"{path: ["id"], operator: ContainsAny, valueText: ["a", "b"]}"#),
            r#"{"operator":"OPERATOR_CONTAINS_ANY","valueTextArray":{"values":["a","b"]},"target":{"property":"_id"}}"#
        );
        assert_eq!(
            grpc(r#"{path: ["n"], operator: ContainsNone, valueInt: [1, 2]}"#),
            r#"{"operator":"OPERATOR_CONTAINS_NONE","valueIntArray":{"values":["1","2"]},"target":{"property":"n"}}"#
        );
        assert_eq!(
            grpc(r#"{path: ["when"], operator: LessThan, valueDate: "2024-01-31T00:00:00Z"}"#),
            r#"{"operator":"OPERATOR_LESS_THAN","valueText":"2024-01-31T00:00:00Z","target":{"property":"when"}}"#
        );
        assert_eq!(
            grpc(r#"{path: ["by", "Author", "id"], operator: Equal, valueText: "a1"}"#),
            r#"{"operator":"OPERATOR_EQUAL","valueText":"a1","target":{"multiTarget":{"on":"by","target":{"property":"_id"},"targetCollection":"Author"}}}"#
        );
        assert_eq!(
            grpc(
                r#"{path: ["at"], operator: WithinGeoRange, valueGeoRange: {geoCoordinates: {latitude: 52.5, longitude: 4.5}, distance: {max: 2000}}}"#
            ),
            r#"{"operator":"OPERATOR_WITHIN_GEO_RANGE","valueGeo":{"latitude":52.5,"longitude":4.5,"distance":2000.0},"target":{"property":"at"}}"#
        );
        assert_eq!(
            grpc(r#"{path: ["ok"], operator: IsNull, valueBoolean: true}"#),
            r#"{"operator":"OPERATOR_IS_NULL","valueBoolean":true,"target":{"property":"ok"}}"#
        );
    }

    #[test]
    fn what_isnt_a_where_is_refused() {
        // What it is on the first line, why on the second: whole sentences.
        for (text, why) in [
            (
                r#"{path: ["n"], operator: Equal, valueInt: "x"}"#,
                r#"valueInt lleva un entero o una lista de enteros, no "x"."#,
            ),
            (
                r#"{path: ["a", "B"], operator: Equal, valueInt: 1}"#,
                r#"El path ["a","B"] no es válido: tiene que nombrar una propiedad, o una referencia seguida de la colección a la que apunta y de una propiedad de esa colección."#,
            ),
            (
                r#"{path: ["n"], valueInt: 1}"#,
                "Al where le falta su operator.",
            ),
            ("[1, 2]", "Un where es un objeto JSON."),
            (
                "n > 3",
                "No se puede leer como un valor de GraphQL ni como JSON.",
            ),
        ] {
            let e = where_of(text).unwrap_err().to_string();
            let lines: Vec<&str> = e.lines().collect();
            assert_eq!(lines.len(), 2, "{e}");
            assert!(
                lines[0].starts_with("El filtro «")
                    && lines[0].ends_with("o como un Filters de gRPC."),
                "{e}"
            );
            assert_eq!(lines[1], why);
        }
        for bad in [
            "",
            "n > 3",
            "[1, 2]",
            r#"{path: ["n"]}) { x } } } { Get { Other { y"#,
            r#"{path: ["n"], operator: Equal, valueInt: 1}, limit: 1"#,
            r#"{path: ["n"]"#,
            "\"text\"",
            r#"{path: ["n"], operator: Equals, valueInt: 1}"#,
            r#"{path: ["n"], operator: Equal, valueInt: "x"}"#,
            r#"{path: ["n"], operator: Equal, valueFoo: 1}"#,
            r#"{path: ["a", "B"], operator: Equal, valueInt: 1}"#,
            r#"{"operator": "OPERATOR_EQUAL", "targett": {}}"#,
            "{path: [\"n\"], operator: Equal, valueInt: $v}",
        ] {
            assert!(matches!(where_of(bad), Err(Error::Query(_))), "{bad:?}");
        }
    }

    #[test]
    fn graphql_values_as_json() {
        assert_eq!(
            gql_value(r#"{a: [1, -2.5, "x\"y"], b: Equal, c: null, d: true}"#)
                .unwrap()
                .compact(),
            r#"{"a":[1,-2.5,"x\"y"],"b":"Equal","c":null,"d":true}"#
        );
        assert!(gql_value("{a: 1} {b: 2}").is_none());
        assert!(gql_value("{a 1}").is_none());
    }
}
