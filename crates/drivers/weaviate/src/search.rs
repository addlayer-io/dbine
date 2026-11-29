//! The searches DBine sends itself over Weaviate's gRPC API, and the
//! objects they bring as the rest of the driver reads them.
//!
//! - **Requests.** Every property of a collection by name (blobs too, which
//!   a search leaves out unless named; nested objects with their own
//!   properties; a reference by the id it points at, once per collection it
//!   points to), its id and, when the read wants them, its vectors.
//! - **Objects.** An answer's object in REST's shape (`id`, `properties`,
//!   `vector`, `vectors`, as `GET /v1/objects` gives it: what the
//!   transfers' rows and hashes read) or in GraphQL's (`_additional` with
//!   the id, the ranks and the vectors: what the console's rows read). A
//!   value is what REST's JSON says: lists of numbers from their bytes,
//!   geo coordinates and phone numbers as objects, a reference as its
//!   beacons (`weaviate://localhost/<Collection>/<id>`), 32-bit floats
//!   (vectors, distances, coordinates) by their shortest text.

use crate::class::{Class, Property};
use crate::grpc::proto::{
    self as pb, list_value, value, vectors::VectorType, MetadataRequest, MetadataResult,
    ObjectPropertiesRequest, PropertiesRequest, PropertiesResult, RefPropertiesRequest,
    SearchRequest, SearchResult,
};
use dbine_driver_elasticsearch::json::{Obj, J};

/// A 32-bit float as JSON writes it (the shortest text that reads back the
/// same float), so `0.1f32` is `0.1`, not `0.10000000149011612`.
pub fn f32_j(x: f32) -> J {
    if !x.is_finite() {
        return J::Null;
    }
    x.to_string()
        .parse::<serde_json::Number>()
        .map_or(J::Null, J::Num)
}

/// A 64-bit float as REST's JSON writes it: a whole one without `.0`.
fn f64_j(x: f64) -> J {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        return J::Num((x as i64).into());
    }
    serde_json::Number::from_f64(x).map_or(J::Null, J::Num)
}

fn i64_j(x: i64) -> J {
    J::Num(x.into())
}

/// Little-endian 64-bit values (a list of numbers or integers).
fn chunks8(b: &[u8]) -> impl Iterator<Item = [u8; 8]> + '_ {
    b.as_chunks::<8>().0.iter().copied()
}

fn list_j(l: &pb::ListValue) -> J {
    let strings = |v: &[String]| J::Arr(v.iter().map(|s| J::Str(s.clone())).collect());
    match &l.kind {
        Some(list_value::Kind::NumberValues(n)) => J::Arr(
            chunks8(&n.values)
                .map(|c| f64_j(f64::from_le_bytes(c)))
                .collect(),
        ),
        Some(list_value::Kind::IntValues(n)) => J::Arr(
            chunks8(&n.values)
                .map(|c| i64_j(i64::from_le_bytes(c)))
                .collect(),
        ),
        Some(list_value::Kind::BoolValues(b)) => {
            J::Arr(b.values.iter().map(|x| J::Bool(*x)).collect())
        }
        Some(list_value::Kind::TextValues(t)) => strings(&t.values),
        Some(list_value::Kind::DateValues(t)) => strings(&t.values),
        Some(list_value::Kind::UuidValues(t)) => strings(&t.values),
        Some(list_value::Kind::ObjectValues(o)) => J::Arr(
            o.values
                .iter()
                .map(|p| J::Obj(props_obj(p, true)))
                .collect(),
        ),
        None => J::Arr(Vec::new()),
    }
}

/// A property's value as REST's JSON gives it.
pub fn value_j(v: &pb::Value) -> J {
    match &v.kind {
        Some(value::Kind::NumberValue(n)) => f64_j(*n),
        Some(value::Kind::IntValue(n)) => i64_j(*n),
        Some(value::Kind::BoolValue(b)) => J::Bool(*b),
        Some(
            value::Kind::TextValue(s)
            | value::Kind::DateValue(s)
            | value::Kind::UuidValue(s)
            | value::Kind::BlobValue(s),
        ) => J::Str(s.clone()),
        Some(value::Kind::ObjectValue(p)) => J::Obj(props_obj(p, true)),
        Some(value::Kind::ListValue(l)) => list_j(l),
        Some(value::Kind::GeoValue(g)) => J::Obj(vec![
            ("latitude".into(), f32_j(g.latitude)),
            ("longitude".into(), f32_j(g.longitude)),
        ]),
        Some(value::Kind::PhoneValue(p)) => {
            let mut o: Obj = Vec::new();
            if p.country_code != 0 {
                o.push(("countryCode".into(), J::Num(p.country_code.into())));
            }
            for (k, v) in [
                ("defaultCountry", &p.default_country),
                ("input", &p.input),
                ("internationalFormatted", &p.international_formatted),
            ] {
                if !v.is_empty() {
                    o.push((k.into(), J::Str(v.clone())));
                }
            }
            if p.national != 0 {
                o.push(("national".into(), J::Num(p.national.into())));
            }
            if !p.national_formatted.is_empty() {
                o.push((
                    "nationalFormatted".into(),
                    J::Str(p.national_formatted.clone()),
                ));
            }
            o.push(("valid".into(), J::Bool(p.valid)));
            J::Obj(o)
        }
        Some(value::Kind::NullValue(_)) | None => J::Null,
    }
}

/// An object's properties, sorted by name as Weaviate keeps them;
/// `nulls`: those without a value too.
fn props_obj(p: &pb::Properties, nulls: bool) -> Obj {
    p.fields
        .iter()
        .map(|(k, v)| (k.clone(), value_j(v)))
        .filter(|(_, v)| nulls || !matches!(v, J::Null))
        .collect()
}

/// Several vectors per object: the inner vectors' size (16 bits), then
/// their floats.
fn multi_j(b: &[u8]) -> J {
    if b.len() < 2 {
        return J::Arr(Vec::new());
    }
    let dims = u16::from_le_bytes([b[0], b[1]]) as usize;
    let floats = dbine_driver::vector::from_f32_le(&b[2..]).unwrap_or_default();
    if dims == 0 {
        return J::Arr(Vec::new());
    }
    J::Arr(
        floats
            .chunks(dims)
            .map(|c| J::Arr(c.iter().map(|x| f32_j(*x)).collect()))
            .collect(),
    )
}

fn single_j(b: &[u8]) -> J {
    J::Arr(
        dbine_driver::vector::from_f32_le(b)
            .unwrap_or_default()
            .into_iter()
            .map(f32_j)
            .collect(),
    )
}

/// An object's vectors: the default one (`None`: none came) and the named
/// ones.
#[allow(deprecated)]
pub fn vectors_of(m: &MetadataResult) -> (Option<J>, Obj) {
    let default = if !m.vector_bytes.is_empty() {
        Some(single_j(&m.vector_bytes))
    } else if !m.vector.is_empty() {
        Some(J::Arr(m.vector.iter().map(|x| f32_j(*x)).collect()))
    } else {
        None
    };
    let named = m
        .vectors
        .iter()
        .map(|v| {
            let x = if v.r#type == VectorType::MultiFp32 as i32 {
                multi_j(&v.vector_bytes)
            } else {
                single_j(&v.vector_bytes)
            };
            (v.name.clone(), x)
        })
        .collect();
    (default, named)
}

/// The references of an object, each as its beacons (the targets of a
/// property asked once per collection, together).
fn refs_obj(p: &PropertiesResult) -> Obj {
    let mut out: Obj = Vec::new();
    for r in &p.ref_props {
        let beacons: Vec<J> = r
            .properties
            .iter()
            .filter_map(|t| {
                let id = t.metadata.as_ref().map(|m| m.id.as_str())?;
                Some(J::Obj(vec![(
                    "beacon".into(),
                    J::Str(format!("weaviate://localhost/{}/{id}", t.target_collection)),
                )]))
            })
            .collect();
        match out.iter_mut().find(|(k, _)| *k == r.prop_name) {
            Some((_, J::Arr(a))) => a.extend(beacons),
            _ => out.push((r.prop_name.clone(), J::Arr(beacons))),
        }
    }
    out
}

/// An answer's object in REST's shape: `id`, `properties` (without nulls;
/// references as beacons), `vector`, `vectors`.
pub fn rest_object(r: &SearchResult) -> J {
    let mut o: Obj = Vec::new();
    if let Some(m) = &r.metadata {
        o.push(("id".into(), J::Str(m.id.clone())));
    }
    let mut props: Obj = Vec::new();
    if let Some(p) = &r.properties {
        if let Some(non_ref) = &p.non_ref_props {
            props = props_obj(non_ref, false);
        }
        props.extend(
            refs_obj(p)
                .into_iter()
                .filter(|(_, v)| v.as_arr().is_some_and(|a| !a.is_empty())),
        );
    }
    o.push(("properties".into(), J::Obj(props)));
    if let Some(m) = &r.metadata {
        let (default, named) = vectors_of(m);
        if let Some(d) = default {
            o.push(("vector".into(), d));
        }
        if !named.is_empty() {
            o.push(("vectors".into(), J::Obj(named)));
        }
    }
    J::Obj(o)
}

/// An answer's object as GraphQL's `Get` gives it: its properties (nulls
/// too, references as beacons), then `_additional` with its id, the ranks
/// and times the search gave and its vectors.
pub fn graphql_item(r: &SearchResult) -> J {
    let mut o: Obj = Vec::new();
    if let Some(p) = &r.properties {
        if let Some(non_ref) = &p.non_ref_props {
            o = props_obj(non_ref, true);
        }
        o.extend(refs_obj(p));
    }
    let mut add: Obj = Vec::new();
    if let Some(m) = &r.metadata {
        if !m.id.is_empty() {
            add.push(("id".into(), J::Str(m.id.clone())));
        }
        if m.distance_present {
            add.push(("distance".into(), f32_j(m.distance)));
        }
        if m.certainty_present {
            add.push(("certainty".into(), f32_j(m.certainty)));
        }
        if m.score_present {
            add.push(("score".into(), f32_j(m.score)));
        }
        if m.explain_score_present {
            add.push(("explainScore".into(), J::Str(m.explain_score.clone())));
        }
        if m.rerank_score_present {
            add.push(("rerankScore".into(), f64_j(m.rerank_score)));
        }
        if m.creation_time_unix_present {
            add.push(("creationTimeUnix".into(), i64_j(m.creation_time_unix)));
        }
        if m.last_update_time_unix_present {
            add.push(("lastUpdateTimeUnix".into(), i64_j(m.last_update_time_unix)));
        }
        if m.is_consistent_present {
            add.push((
                "isConsistent".into(),
                J::Bool(m.is_consistent.unwrap_or_default()),
            ));
        }
        let (default, named) = vectors_of(m);
        if let Some(d) = default {
            add.push(("vector".into(), d));
        }
        if !named.is_empty() {
            add.push(("vectors".into(), J::Obj(named)));
        }
    }
    if let Some(g) = r
        .generative
        .as_ref()
        .and_then(|g| g.values.first())
        .map(|v| v.result.clone())
    {
        add.push(("generate".into(), J::Str(g)));
    }
    o.push(("_additional".into(), J::Obj(add)));
    J::Obj(o)
}

/// A nested object property, with its own properties.
fn object_request(p: &Property) -> ObjectPropertiesRequest {
    ObjectPropertiesRequest {
        prop_name: p.name.clone(),
        primitive_properties: p
            .nested
            .iter()
            .filter(|n| n.base() != "object")
            .map(|n| n.name.clone())
            .collect(),
        object_properties: p
            .nested
            .iter()
            .filter(|n| n.base() == "object")
            .map(object_request)
            .collect(),
    }
}

/// Every property of `class` by name: primitives (blobs too), nested
/// objects whole, references by the id they point at (once per target
/// collection: Weaviate asks for one when there are several).
pub fn properties_request(class: &Class) -> PropertiesRequest {
    let mut req = PropertiesRequest::default();
    for p in &class.properties {
        if p.is_ref() {
            for target in &p.data_type {
                req.ref_properties.push(RefPropertiesRequest {
                    reference_property: p.name.clone(),
                    target_collection: if p.data_type.len() > 1 {
                        target.clone()
                    } else {
                        String::new()
                    },
                    properties: Some(PropertiesRequest::default()),
                    metadata: Some(MetadataRequest {
                        uuid: true,
                        ..Default::default()
                    }),
                });
            }
        } else if p.base() == "object" && !p.nested.is_empty() {
            req.object_properties.push(object_request(p));
        } else {
            req.non_ref_properties.push(p.name.clone());
        }
    }
    req
}

/// The id and, with `vectors`, every vector of `class`.
pub fn metadata_request(class: &Class, vectors: bool) -> MetadataRequest {
    let mut m = MetadataRequest {
        uuid: true,
        ..Default::default()
    };
    if vectors {
        m.vector = class.vectors.iter().any(|v| v.name.is_empty());
        m.vectors = class
            .vectors
            .iter()
            .filter(|v| !v.name.is_empty())
            .map(|v| v.name.clone())
            .collect();
    }
    m
}

/// A search of `class` (or its tenant) with nothing in it yet.
pub fn request(class: &str, tenant: Option<&str>) -> SearchRequest {
    let mut r = SearchRequest {
        collection: class.to_string(),
        tenant: tenant.unwrap_or_default().to_string(),
        ..Default::default()
    };
    crate::grpc::flags(&mut r);
    r
}

/// Ids only: no property at all (an empty list asks for none).
pub fn ids_only() -> (Option<PropertiesRequest>, Option<MetadataRequest>) {
    (
        Some(PropertiesRequest::default()),
        Some(MetadataRequest {
            uuid: true,
            ..Default::default()
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::class::tests::article;

    fn val(k: value::Kind) -> pb::Value {
        pb::Value { kind: Some(k) }
    }

    #[test]
    fn values_read_as_rest_writes_them() {
        assert_eq!(f32_j(0.1).compact(), "0.1");
        assert_eq!(f32_j(52.3).compact(), "52.3");
        assert_eq!(f32_j(f32::NAN), J::Null);
        let ints: Vec<u8> = [1i64, -2].iter().flat_map(|x| x.to_le_bytes()).collect();
        let nums: Vec<u8> = [1.5f64, 2.0].iter().flat_map(|x| x.to_le_bytes()).collect();
        let cases = [
            (val(value::Kind::IntValue(3)), "3"),
            (val(value::Kind::NumberValue(7.0)), "7"),
            (val(value::Kind::NumberValue(0.5)), "0.5"),
            (val(value::Kind::TextValue("a".into())), "\"a\""),
            (
                val(value::Kind::ListValue(pb::ListValue {
                    kind: Some(list_value::Kind::IntValues(pb::IntValues { values: ints })),
                })),
                "[1,-2]",
            ),
            (
                val(value::Kind::ListValue(pb::ListValue {
                    kind: Some(list_value::Kind::NumberValues(pb::NumberValues {
                        values: nums,
                    })),
                })),
                "[1.5,2]",
            ),
            (
                val(value::Kind::GeoValue(pb::GeoCoordinate {
                    longitude: 4.9,
                    latitude: 52.3,
                })),
                r#"{"latitude":52.3,"longitude":4.9}"#,
            ),
            (val(value::Kind::NullValue(0)), "null"),
        ];
        for (v, want) in cases {
            assert_eq!(value_j(&v).compact(), want);
        }
        let phone = value_j(&val(value::Kind::PhoneValue(pb::PhoneNumber {
            country_code: 31,
            input: "+31 20 1234567".into(),
            international_formatted: "+31 20 123 4567".into(),
            national: 201234567,
            national_formatted: "020 123 4567".into(),
            valid: true,
            ..Default::default()
        })));
        assert_eq!(
            phone.compact(),
            r#"{"countryCode":31,"input":"+31 20 1234567","internationalFormatted":"+31 20 123 4567","national":201234567,"nationalFormatted":"020 123 4567","valid":true}"#
        );
    }

    fn f32s(v: &[f32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    #[test]
    fn objects_in_rests_shape_and_in_graphqls() {
        let mut multi = 2u16.to_le_bytes().to_vec();
        multi.extend(f32s(&[1.0, 0.0, 0.5, 0.25]));
        let r = SearchResult {
            properties: Some(PropertiesResult {
                non_ref_props: Some(pb::Properties {
                    fields: [
                        (
                            "title".to_string(),
                            val(value::Kind::TextValue("uno".into())),
                        ),
                        ("n".to_string(), val(value::Kind::NullValue(0))),
                    ]
                    .into_iter()
                    .collect(),
                }),
                ref_props: vec![
                    pb::RefPropertiesResult {
                        prop_name: "by".into(),
                        properties: vec![PropertiesResult {
                            target_collection: "Author".into(),
                            metadata: Some(MetadataResult {
                                id: "a1".into(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }],
                    },
                    pb::RefPropertiesResult {
                        prop_name: "by".into(),
                        properties: vec![PropertiesResult {
                            target_collection: "Editor".into(),
                            metadata: Some(MetadataResult {
                                id: "e1".into(),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }],
                    },
                ],
                ..Default::default()
            }),
            metadata: Some(MetadataResult {
                id: "o1".into(),
                distance: 0.25,
                distance_present: true,
                vectors: vec![
                    pb::Vectors {
                        name: "text".into(),
                        vector_bytes: f32s(&[0.1, 0.2]),
                        r#type: VectorType::SingleFp32 as i32,
                        ..Default::default()
                    },
                    pb::Vectors {
                        name: "colbert".into(),
                        vector_bytes: multi,
                        r#type: VectorType::MultiFp32 as i32,
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            rest_object(&r).compact(),
            concat!(
                r#"{"id":"o1","properties":{"title":"uno","by":[{"beacon":"weaviate://localhost/Author/a1"},{"beacon":"weaviate://localhost/Editor/e1"}]},"#,
                r#""vectors":{"text":[0.1,0.2],"colbert":[[1,0],[0.5,0.25]]}}"#
            )
        );
        assert_eq!(
            graphql_item(&r).compact(),
            concat!(
                r#"{"n":null,"title":"uno","by":[{"beacon":"weaviate://localhost/Author/a1"},{"beacon":"weaviate://localhost/Editor/e1"}],"#,
                r#""_additional":{"id":"o1","distance":0.25,"vectors":{"text":[0.1,0.2],"colbert":[[1,0],[0.5,0.25]]}}}"#
            )
        );
        // The default vector, from its bytes.
        let d = SearchResult {
            metadata: Some(MetadataResult {
                id: "o2".into(),
                vector_bytes: f32s(&[0.5, 1.0]),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            rest_object(&d).compact(),
            r#"{"id":"o2","properties":{},"vector":[0.5,1]}"#
        );
    }

    #[test]
    fn a_read_asks_for_every_property_by_name() {
        let c = article();
        let p = properties_request(&c);
        assert_eq!(
            p.non_ref_properties,
            ["title", "n", "price", "tags", "geo", "phone", "when"]
        );
        assert_eq!(p.object_properties.len(), 1);
        assert_eq!(p.object_properties[0].prop_name, "meta");
        assert_eq!(p.object_properties[0].primitive_properties, ["a"]);
        assert_eq!(p.object_properties[0].object_properties[0].prop_name, "b");
        let refs: Vec<(&str, &str)> = p
            .ref_properties
            .iter()
            .map(|r| (r.reference_property.as_str(), r.target_collection.as_str()))
            .collect();
        assert_eq!(refs, [("by", "Author"), ("by", "Editor")]);
        let m = metadata_request(&c, true);
        assert!(m.uuid && !m.vector);
        assert_eq!(m.vectors, ["text", "colbert", "image"]);
        assert!(metadata_request(&c, false).vectors.is_empty());
    }
}
