use super::*;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::json;

/// JSON read into a [`Node`] with its keys in document order, whatever
/// serde_json's map does.
struct Ordered(Node);

impl<'de> serde::Deserialize<'de> for Ordered {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Ordered;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Ordered, E> {
                Ok(Ordered(Node::Prim(Value::Null)))
            }
            fn visit_bool<E>(self, b: bool) -> Result<Ordered, E> {
                Ok(Ordered(Node::Prim(Value::Bool(b))))
            }
            fn visit_i64<E>(self, n: i64) -> Result<Ordered, E> {
                Ok(Ordered(Node::Prim(json!(n))))
            }
            fn visit_u64<E>(self, n: u64) -> Result<Ordered, E> {
                Ok(Ordered(Node::Prim(json!(n))))
            }
            fn visit_f64<E>(self, n: f64) -> Result<Ordered, E> {
                Ok(Ordered(Node::Prim(json!(n))))
            }
            fn visit_str<E>(self, s: &str) -> Result<Ordered, E> {
                Ok(Ordered(Node::Prim(Value::String(s.into()))))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some(Ordered(n)) = a.next_element()? {
                    out.push(n);
                }
                Ok(Ordered(Node::Arr(out)))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<Ordered, A::Error> {
                let mut out = Vec::new();
                while let Some((k, Ordered(v))) = m.next_entry::<String, Ordered>()? {
                    out.push((k, v));
                }
                Ok(Ordered(Node::Obj(out)))
            }
        }
        d.deserialize_any(V)
    }
}

fn toon(json: &str) -> String {
    let Ordered(n) = serde_json::from_str(json).unwrap();
    encode(&n)
}

#[test]
fn toon_primitives_and_quoting() {
    for (input, expected) in [
        (r#""hello""#, "hello"),
        (r#""""#, r#""""#),
        (r#"" padded ""#, r#"" padded ""#),
        ("\"\\ttab\"", r#""\ttab""#),
        (r#""true""#, r#""true""#),
        (r#""null""#, r#""null""#),
        (r#""True""#, "True"),
        (r#""42""#, r#""42""#),
        (r#""-3.14""#, r#""-3.14""#),
        (r#""05""#, r#""05""#),
        (r#""1e-6""#, r#""1e-6""#),
        (r#""+1""#, r#""+1""#),
        (r#""1.""#, "1."),
        (r#""a:b""#, r#""a:b""#),
        (r#""say \"hi\"""#, r#""say \"hi\"""#),
        (r#""C:\\x""#, r#""C:\\x""#),
        (r#""[x]""#, r#""[x]""#),
        (r#""{x}""#, r#""{x}""#),
        (r#""a,b""#, r#""a,b""#),
        (r#""-""#, r#""-""#),
        (r#""-x""#, r#""-x""#),
        (r##""#tag""##, r##""#tag""##),
        (r#""line\nbreak""#, r#""line\nbreak""#),
        (r#""cr\rlf""#, r#""cr\rlf""#),
        (r#""bell\u0007""#, r#""bell\u0007""#),
        (r#""café ☕ inside spaces""#, "café ☕ inside spaces"),
        (r#""a|b""#, "a|b"),
        ("null", "null"),
        ("true", "true"),
        ("42", "42"),
        ("-7", "-7"),
        ("3.14", "3.14"),
        ("-0.0", "0"),
        ("1e6", "1000000"),
        ("1.5000", "1.5"),
        ("0.000001", "0.000001"),
        ("100000000000000000000", "100000000000000000000"),
    ] {
        assert_eq!(toon(input), expected, "{input}");
    }
    // A byte-order mark at the start of a root string is quoted.
    assert_eq!(encode(&Node::Prim(json!("\u{feff}x"))), "\"\u{feff}x\"");
}

#[test]
fn toon_keys_are_bare_only_when_identifiers() {
    assert_eq!(
        toon(r#"{"id":1,"user.name":"a","my-key":2,"":3,"2x":4,"_ok":5}"#),
        "id: 1\nuser.name: a\n\"my-key\": 2\n\"\": 3\n\"2x\": 4\n_ok: 5"
    );
}

#[test]
fn toon_objects_nest_by_indentation() {
    assert_eq!(
        toon(r#"{"a":{"b":{"c":1}},"e":{},"f":null}"#),
        "a:\n  b:\n    c: 1\ne:\nf: null"
    );
    assert_eq!(toon("{}"), "");
}

#[test]
fn toon_primitive_arrays_are_inline() {
    assert_eq!(
        toon(r#"{"tags":["a","b,c",""," x",1,null,true],"none":[]}"#),
        "tags[7]: a,\"b,c\",\"\",\" x\",1,null,true\nnone: []"
    );
    assert_eq!(toon("[]"), "[]");
    assert_eq!(toon("[1,2]"), "[2]: 1,2");
}

#[test]
fn toon_uniform_objects_are_a_table() {
    assert_eq!(
        toon(
            r#"{"rows":[{"id":1,"name":"Ann","note":null},{"name":"Bob, Jr.","id":2,"note":"x: y"}]}"#
        ),
        "rows[2]{id,name,note}:\n  1,Ann,null\n  2,\"Bob, Jr.\",\"x: y\""
    );
    // Columns of uniform objects are nested field groups.
    assert_eq!(
        toon(r#"[{"id":1,"at":{"x":1,"y":2}},{"id":2,"at":{"y":4,"x":3}}]"#),
        "[2]{id,at{x,y}}:\n  1,1,2\n  2,3,4"
    );
}

#[test]
fn toon_non_uniform_arrays_use_the_list_form() {
    // Different keys, a nested array, an empty object, mixed kinds.
    assert_eq!(
        toon(r#"{"items":[{"a":1},{"b":2}]}"#),
        "items[2]:\n  - a: 1\n  - b: 2"
    );
    assert_eq!(
        toon(r#"{"items":[{"id":1,"tags":["x","y"]},{"id":2,"tags":[]}]}"#),
        "items[2]:\n  - id: 1\n    tags[2]: x,y\n  - id: 2\n    tags: []"
    );
    assert_eq!(
        toon(r#"{"items":[1,{"a":1},[2,3],[],{}]}"#),
        "items[5]:\n  - 1\n  - a: 1\n  - [2]: 2,3\n  - [0]:\n  -"
    );
    // A null where the other rows have an object: not a table.
    assert_eq!(
        toon(r#"[{"d":{"x":1}},{"d":null}]"#),
        "[2]:\n  - d:\n      x: 1\n  - d: null"
    );
    // Arrays of arrays of objects nest list items.
    assert_eq!(
        toon(r#"{"m":[[{"a":1},{"a":2}]]}"#),
        "m[1]:\n  - [2]:\n    - a: 1\n    - a: 2"
    );
}

#[test]
fn toon_list_item_first_field_scopes_go_two_levels_deeper() {
    assert_eq!(
        toon(r#"[{"rows":[{"a":1},{"a":2}],"n":1},{"o":{"p":1}}]"#),
        "[2]:\n  - rows[2]{a}:\n      1\n      2\n    n: 1\n  - o:\n      p: 1"
    );
}

#[test]
fn toon_objects_of_uniform_objects_are_keyed_tables() {
    assert_eq!(
        toon(r#"{"users":{"ana":{"age":30,"admin":true},"beto":{"age":41,"admin":false}}}"#),
        "users[2:]{age,admin}:\n  ana: 30,true\n  beto: 41,false"
    );
    // One entry stays nested.
    assert_eq!(
        toon(r#"{"u":{"ana":{"age":30}}}"#),
        "u:\n  ana:\n    age: 30"
    );
}

#[test]
fn toon_other_delimiters_and_indents() {
    let Ordered(n) =
        serde_json::from_str(r#"{"rows":[{"a":"x,y","b":"p|q"}],"t":["a|b"]}"#).unwrap();
    assert_eq!(
        encode_with(
            &n,
            Options {
                indent: 2,
                delimiter: '|'
            }
        ),
        "rows[1|]{a|b}:\n  x,y|\"p|q\"\nt[1|]: \"a|b\""
    );
    let Ordered(n) = serde_json::from_str(r#"{"a":{"b":1}}"#).unwrap();
    assert_eq!(
        encode_with(
            &n,
            Options {
                indent: 4,
                delimiter: ','
            }
        ),
        "a:\n    b: 1"
    );
}

/// The spec's own encoder fixtures (github.com/toon-format/spec,
/// tests/fixtures/encode): `TOON_FIXTURES=<that folder> cargo test -p dbine
/// toon_spec_fixtures -- --ignored`.
#[test]
#[ignore]
fn toon_spec_fixtures() {
    let Some(dir) = std::env::var_os("TOON_FIXTURES") else {
        return;
    };
    let mut failed = Vec::new();
    let mut count = 0;
    for f in std::fs::read_dir(dir).unwrap() {
        let path = f.unwrap().path();
        let text = std::fs::read_to_string(&path).unwrap();
        let suite: Value = serde_json::from_str(&text).unwrap();
        // The inputs again, keys in order.
        #[derive(serde::Deserialize)]
        struct Case {
            input: Ordered,
        }
        #[derive(serde::Deserialize)]
        struct Suite {
            tests: Vec<Case>,
        }
        let ordered: Suite = serde_json::from_str(&text).unwrap();
        for (t, case) in suite["tests"].as_array().unwrap().iter().zip(ordered.tests) {
            count += 1;
            let o = &t["options"];
            let opts = Options {
                indent: o["indentSize"].as_u64().unwrap_or(2) as usize,
                delimiter: o["delimiter"]
                    .as_str()
                    .and_then(|d| d.chars().next())
                    .unwrap_or(','),
            };
            let got = encode_with(&case.input.0, opts);
            if got != t["expected"].as_str().unwrap() {
                failed.push(format!(
                    "{}: {}\n--- expected\n{}\n--- got\n{got}",
                    path.file_name().unwrap().to_string_lossy(),
                    t["name"],
                    t["expected"].as_str().unwrap()
                ));
            }
        }
    }
    assert!(count > 0, "no fixtures in TOON_FIXTURES");
    eprintln!("{count} TOON fixtures");
    assert!(
        failed.is_empty(),
        "{} of {count} failed:\n{}",
        failed.len(),
        failed.join("\n\n")
    );
}
