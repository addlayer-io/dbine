//! Weaviate's requests as proto3 JSON, the form grpcurl, Postman and the
//! protobuf libraries take: field names in lowerCamelCase or as the
//! `.proto` writes them, enums by name (`"OPERATOR_EQUAL"`), bytes in
//! base64, 64-bit integers as numbers or strings. The console's `SEARCH`
//! and `AGGREGATE` take Weaviate's own `SearchRequest` and
//! `AggregateRequest` so (see `crate::console`), read against the
//! protocol's descriptors (`weaviate_v1.bin`): a name the protocol doesn't
//! have is an error, not a field silently left out.

use prost::Message;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor};
use std::sync::OnceLock;

pub const SEARCH_REQUEST: &str = "weaviate.v1.SearchRequest";
pub const AGGREGATE_REQUEST: &str = "weaviate.v1.AggregateRequest";
pub const FILTERS: &str = "weaviate.v1.Filters";

/// The protocol's descriptors.
pub fn pool() -> &'static DescriptorPool {
    static POOL: OnceLock<DescriptorPool> = OnceLock::new();
    POOL.get_or_init(|| {
        DescriptorPool::decode(include_bytes!("weaviate_v1.bin").as_slice())
            .expect("the descriptor set built with the driver")
    })
}

/// A message's descriptor by its full name (`weaviate.v1.SearchRequest`).
pub fn descriptor(name: &str) -> MessageDescriptor {
    pool()
        .get_message_by_name(name)
        .unwrap_or_else(|| panic!("{name} is in the descriptor set"))
}

/// Why a text isn't the request, and where (1-based line and column of
/// the JSON text; 0 when it's the message as a whole).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError {
    pub message: String,
    pub line: usize,
    pub column: usize,
}

/// The JSON text as the message `name`, and that message as Weaviate gets
/// it.
pub fn dynamic(name: &str, text: &str) -> Result<DynamicMessage, JsonError> {
    let at = |e: &serde_json::Error| JsonError {
        message: e.to_string(),
        line: e.line(),
        column: e.column(),
    };
    let mut de = serde_json::Deserializer::from_str(text);
    let m = DynamicMessage::deserialize(descriptor(name), &mut de).map_err(|e| at(&e))?;
    de.end().map_err(|e| at(&e))?;
    Ok(m)
}

/// The JSON text as the generated message `T` (named `name`).
pub fn parse<T: Message + Default>(name: &str, text: &str) -> Result<T, JsonError> {
    let m = dynamic(name, text)?;
    T::decode(m.encode_to_vec().as_slice()).map_err(|e| JsonError {
        message: e.to_string(),
        line: 0,
        column: 0,
    })
}

/// A message as proto3 JSON (lowerCamelCase, enums by name, the fields
/// left at their defaults out), keys in the order of the `.proto`.
pub fn to_text<T: Message>(name: &str, msg: &T) -> String {
    let m = DynamicMessage::decode(descriptor(name), msg.encode_to_vec().as_slice())
        .expect("a message of the protocol");
    serde_json::to_string(&m).unwrap_or_default()
}

/// A message as proto3 JSON with its 64-bit integers as numbers (for rows,
/// not to send back).
pub fn to_numbers<T: Message>(name: &str, msg: &T) -> String {
    let m = DynamicMessage::decode(descriptor(name), msg.encode_to_vec().as_slice())
        .expect("a message of the protocol");
    let options = prost_reflect::SerializeOptions::new().stringify_64_bit_integers(false);
    let mut out = serde_json::Serializer::new(Vec::new());
    match m.serialize_with_options(&mut out, &options) {
        Ok(()) => String::from_utf8(out.into_inner()).unwrap_or_default(),
        Err(_) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grpc::proto::{self, SearchRequest};

    #[test]
    fn a_search_request_in_camel_case_or_as_the_proto_writes_it() {
        let a: SearchRequest = parse(
            SEARCH_REQUEST,
            r#"{"collection": "Article", "limit": 5, "nearVector": {"vector": [0.5, 1]},
                "filters": {"operator": "OPERATOR_EQUAL", "target": {"property": "n"}, "valueInt": "3"},
                "metadata": {"uuid": true, "distance": true}, "sortBy": [{"path": ["n"]}]}"#,
        )
        .unwrap();
        let b: SearchRequest = parse(
            SEARCH_REQUEST,
            r#"{"collection": "Article", "limit": 5, "near_vector": {"vector": [0.5, 1]},
                "filters": {"operator": 1, "target": {"property": "n"}, "value_int": 3},
                "metadata": {"uuid": true, "distance": true}, "sort_by": [{"path": ["n"]}]}"#,
        )
        .unwrap();
        assert_eq!(a, b);
        assert_eq!(a.limit, 5);
        #[allow(deprecated)]
        let v = a.near_vector.as_ref().unwrap().vector.clone();
        assert_eq!(v, [0.5, 1.0]);
        assert_eq!(
            a.filters.as_ref().unwrap().test_value,
            Some(proto::filters::TestValue::ValueInt(3))
        );
        // Back to JSON: camelCase, enums by name, in the .proto's order.
        let text = to_text(SEARCH_REQUEST, &a);
        assert!(
            text.starts_with(
                r#"{"collection":"Article","metadata":{"uuid":true,"distance":true},"limit":5"#
            ),
            "{text}"
        );
        assert!(text.contains(r#""operator":"OPERATOR_EQUAL""#), "{text}");
    }

    #[test]
    fn what_the_protocol_doesnt_have_is_an_error_with_its_place() {
        let e = parse::<SearchRequest>(
            SEARCH_REQUEST,
            "{\n  \"collection\": \"A\",\n  \"nearVectr\": {}\n}",
        )
        .unwrap_err();
        assert!(e.message.contains("nearVectr"), "{e:?}");
        assert_eq!(e.line, 3);
        let e = parse::<SearchRequest>(SEARCH_REQUEST, r#"{"limit": "many"}"#).unwrap_err();
        assert!(e.line == 1 && e.column > 0, "{e:?}");
        assert!(parse::<SearchRequest>(SEARCH_REQUEST, r#"{"collection": "A"} {}"#).is_err());
        assert!(parse::<SearchRequest>(SEARCH_REQUEST, "[1]").is_err());
        let e = parse::<SearchRequest>(
            SEARCH_REQUEST,
            r#"{"filters": {"operator": "OPERATOR_EQUALS"}}"#,
        )
        .unwrap_err();
        assert!(e.message.contains("OPERATOR_EQUALS"), "{e:?}");
    }
}
