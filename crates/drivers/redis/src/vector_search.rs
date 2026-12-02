//! The vector search ([`dbine_driver::Driver::vector_search`], see
//! docs/vectors.md): one editor command, a read on any connection.
//!
//! - **A search index** (`kinds::INDEX`): `FT.SEARCH` with a KNN query
//!   (`*=>[KNN k @field $vec AS __distance]`), the query vector a blob of
//!   the field's type in `PARAMS` (written as the edit scripts write one,
//!   its numbers in a trailing comment). Its rows are the documents' `id`,
//!   `__distance` (lower is closer: the index's metric) and fields.
//!   - A threshold (Redis, Dragonfly): a range query
//!     (`@field:[VECTOR_RANGE r $vec]`) sorted by the distance, its best
//!     `k`. valkey-search has no range query, nor sorts by the distance
//!     (its KNN comes sorted).
//!   - Keywords (Redis 8.4+, Dragonfly 1.39+): `FT.HYBRID`, the keywords'
//!     words (any of them, in every TEXT field) fused with the KNN by rank
//!     (`COMBINE RRF`) or by weighted score (`COMBINE LINEAR`, `ALPHA` the
//!     keywords' weight, `BETA` the vector's). Its rows are `__key`,
//!     `__score` (higher is closer) and, on Redis, the index's fields
//!     (Dragonfly leaves the key and score out when fields are loaded).
//!     Older servers refuse it up front, with the version needed.
//!   - The grid's filters aren't offered: the browse doesn't filter on the
//!     server either (see `filtered_browse`), and RediSearch's TAG, NUMERIC
//!     and TEXT matching isn't the grid's.
//! - **A vector set** (`kinds::KEY`, Redis 8): `VSIM … VALUES … WITHSCORES
//!   COUNT k`, whose `score` is a similarity (higher is closer, 1 the same
//!   direction, `1 - d / 2` of the cosine distance `d`); a threshold is
//!   `EPSILON 1 - t`, the most `d / 2` kept. Redis 8.0.0–8.0.3 and
//!   8.2.0–8.2.1 compare `EPSILON` with `d` itself, so there it is
//!   `2 (1 - t)`. Its attributes (`WITHATTRIBS`, 8.2+) are left out, so 8.0
//!   runs it too.
//!
//! The request carries the server's version as the session reported it
//! (`Redis 8.4.0`, `Valkey 8.1.1`, `Dragonfly 2.0.0`), which also names the
//! server (a Redis connection to Dragonfly searches as Dragonfly); an
//! unknown version gets the newest form.
//!
//! The scripts run without a session (the contract gives them none), so
//! the field's type and dimension come from what the open sessions read
//! of the index ([`Known`]); an index no session read is searched as
//! `FLOAT32`, the default type, and the comment says so.

use crate::command::quote_arg;
use crate::vectors::{quote_bytes, FtIndex, Known, Server, Types, VType, VALKEY_KNN_MAX};
use dbine_driver::{
    kinds, Error, Fusion, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};

/// What the server's vector search does.
pub(crate) fn spec(server: Server) -> VectorSearchSpec {
    match server {
        Server::Valkey => VectorSearchSpec {
            max_k: VALKEY_KNN_MAX,
            ..Default::default()
        },
        Server::Redis | Server::Dragonfly => VectorSearchSpec {
            fusions: vec![Fusion::Rrf, Fusion::Weighted],
            threshold: true,
            ..Default::default()
        },
    }
}

/// The score column of a KNN or range search.
const DISTANCE: &str = "__distance";

/// A word of a query, or a field's name after `@`, with RediSearch's
/// punctuation escaped.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if !(c.is_alphanumeric() || c == '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// A number as the commands take it, rounded so `1 - 0.999` reads `0.001`.
fn number(x: f64) -> String {
    ((x * 1e9).round() / 1e9).to_string()
}

/// The server the request's version names, the driver's when it names
/// none, and the version text (`None`: unknown, or without a number).
fn server_of(driver: Server, req: &VectorSearch) -> (Server, Option<&str>) {
    let Some(text) = req
        .server_version
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return (driver, None);
    };
    let lower = text.to_ascii_lowercase();
    let server = if lower.starts_with("valkey") {
        Server::Valkey
    } else if lower.starts_with("dragonfly") {
        Server::Dragonfly
    } else if lower.starts_with("redis") {
        Server::Redis
    } else {
        driver
    };
    let known = !dbine_driver::functions::version_numbers(text).is_empty();
    (server, known.then_some(text))
}

/// Whether a known `version` is older than `min`.
fn below(version: Option<&str>, min: &str) -> bool {
    version.is_some_and(|v| !dbine_driver::functions::version_at_least(v, min))
}

pub(crate) fn search(
    server: Server,
    known: &Known,
    target: &ObjectRef,
    req: &VectorSearch,
) -> Result<VectorSearchScript> {
    let (server, version) = server_of(server, req);
    req.check(&spec(server))?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "Redis busca solo con vectores densos".into(),
        ));
    };
    if req.keywords().is_some() && req.threshold.is_some() {
        return Err(Error::Unsupported(
            "el umbral se aplica a la búsqueda por vector sola, sin palabras clave".into(),
        ));
    }
    if target.kind == kinds::INDEX {
        if req.keywords().is_some() {
            let floor = match server {
                Server::Redis => Some(("Redis", "8.4")),
                Server::Dragonfly => Some(("Dragonfly", "1.39")),
                Server::Valkey => None,
            };
            if let Some((name, min)) = floor.filter(|(_, min)| below(version, min)) {
                return Err(Error::Unsupported(format!(
                    "hace falta {name} {min} o posterior para combinar palabras clave con la búsqueda vectorial (FT.HYBRID)"
                )));
            }
        }
        return index_search(server, known, target, req, values);
    }
    if server != Server::Redis {
        return Err(Error::Unsupported(
            "este servidor no tiene conjuntos vectoriales: buscá en un índice de búsqueda".into(),
        ));
    }
    vset_search(target, req, version)
}

/// Whether the server's `VSIM … EPSILON` compares with the cosine distance
/// itself (0 to 2) rather than with half of it, as 8.0.4+ and 8.2.2+ do.
fn epsilon_is_distance(version: Option<&str>) -> bool {
    let Some(v) = version else { return false };
    let n = dbine_driver::functions::version_numbers(v);
    let at = |i: usize| n.get(i).copied().unwrap_or(0);
    matches!((at(0), at(1), at(2)), (8, 0, 0..=3) | (8, 2, 0..=1))
}

/// `VSIM` over a vector set.
fn vset_search(
    target: &ObjectRef,
    req: &VectorSearch,
    version: Option<&str>,
) -> Result<VectorSearchScript> {
    if req.keywords().is_some() {
        return Err(Error::Unsupported(
            "un conjunto vectorial no combina palabras clave con la búsqueda".into(),
        ));
    }
    let literal = req.dense_literal().unwrap_or_default();
    let numbers: Vec<&str> = literal
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .collect();
    let mut text = format!(
        "VSIM {} VALUES {} {} WITHSCORES COUNT {}",
        quote_arg(&target.name),
        numbers.len(),
        numbers.join(" "),
        req.k
    );
    if let Some(t) = req.threshold {
        if !(0.0..=1.0).contains(&t) {
            return Err(Error::Query(
                "en un conjunto vectorial el umbral es una similitud entre 0 y 1".into(),
            ));
        }
        // The server takes no EPSILON 0: a threshold of 1 keeps what is
        // within float error of the same direction.
        let half = (1.0 - t).max(1e-6);
        let epsilon = if epsilon_is_distance(version) {
            2.0 * half
        } else {
            half
        };
        text.push_str(&format!(" EPSILON {}", number(epsilon)));
    }
    Ok(VectorSearchScript {
        text,
        score_column: "score".into(),
        higher_is_closer: true,
    })
}

/// `FT.SEARCH` (or `FT.HYBRID` with keywords) over a search index.
fn index_search(
    server: Server,
    known: &Known,
    target: &ObjectRef,
    req: &VectorSearch,
    values: &[f64],
) -> Result<VectorSearchScript> {
    let ix: Option<&FtIndex> = known
        .index_for(&target.name, &Types::default())
        .map_err(Error::Query)?;
    let (attribute, ty) = match ix {
        Some(ix) => {
            let f = ix
                .fields
                .iter()
                .find(|f| f.is(&req.column))
                .ok_or_else(|| {
                    Error::Query(format!(
                        "el índice {} no tiene el campo «{}»",
                        target.name, req.column
                    ))
                })?;
            let v = f.vector.as_ref().ok_or_else(|| {
                Error::Query(format!("«{}» no es un campo vectorial", req.column))
            })?;
            if v.dims as usize != values.len() {
                return Err(Error::Query(format!(
                    "el campo «{}» tiene {} dimensiones y el vector de búsqueda {}",
                    req.column,
                    v.dims,
                    values.len()
                )));
            }
            (f.attribute.clone(), v.ty)
        }
        None => (req.column.clone(), VType::F32),
    };
    // The attribute is the server's (whoever made the index named it):
    // as an argument and in the comment it goes as the console writes it,
    // so a line break in it can't start a command.
    let field = escape(&attribute);
    let blob = quote_bytes(&ty.encode(values));
    let comment = format!(
        " # {}: {} {}{}",
        quote_arg(&attribute),
        ty.name(),
        req.dense_literal().unwrap_or_default(),
        if ix.is_none() {
            " (el tipo del campo no se leyó: FLOAT32)"
        } else {
            ""
        }
    );
    let index = quote_arg(&target.name);
    let k = req.k;
    if let Some(kw) = req.keywords() {
        let words: Vec<String> = kw.split_whitespace().map(escape).collect();
        let combine = match req.fusion.unwrap_or(Fusion::Rrf) {
            Fusion::Rrf => "COMBINE RRF 2 CONSTANT 60".to_string(),
            Fusion::Weighted => {
                let a = (req.alpha.unwrap_or(0.5) * 1e9).round() / 1e9;
                format!(
                    "COMBINE LINEAR 4 ALPHA {} BETA {}",
                    number(1.0 - a),
                    number(a)
                )
            }
        };
        // The documents' fields with their key and score (Dragonfly gives
        // neither back once fields are loaded).
        let load = match ix.filter(|_| server == Server::Redis) {
            Some(ix) => {
                let mut fields = vec!["@__key".to_string(), "@__score".to_string()];
                fields.extend(
                    ix.fields
                        .iter()
                        .map(|f| quote_arg(&format!("@{}", f.attribute))),
                );
                format!(" LOAD {} {}", fields.len(), fields.join(" "))
            }
            None => String::new(),
        };
        return Ok(VectorSearchScript {
            text: format!(
                "FT.HYBRID {index} SEARCH {} VSIM {} $vec KNN 2 K {k} {combine} LIMIT 0 {k}{load} PARAMS 2 vec {blob}{comment}",
                quote_arg(&words.join(" | ")),
                quote_arg(&format!("@{field}"))
            ),
            score_column: "__score".into(),
            higher_is_closer: true,
        });
    }
    let query = match req.threshold {
        Some(t) => {
            format!(
                "@{field}:[VECTOR_RANGE {} $vec]=>{{$YIELD_DISTANCE_AS: {DISTANCE}}}",
                number(t)
            )
        }
        None => format!("*=>[KNN {k} @{field} $vec AS {DISTANCE}]"),
    };
    // valkey-search's KNN comes sorted, and it can't sort by the distance.
    let sort = if server == Server::Valkey {
        String::new()
    } else {
        format!(" SORTBY {DISTANCE}")
    };
    // A JSON index's attributes, each in a column, and the distance.
    let ret = match ix.filter(|i| i.on_json && !i.fields.is_empty()) {
        Some(ix) => {
            let mut a: Vec<String> = ix.fields.iter().map(|f| quote_arg(&f.attribute)).collect();
            a.push(DISTANCE.into());
            format!(" RETURN {} {}", a.len(), a.join(" "))
        }
        None => String::new(),
    };
    Ok(VectorSearchScript {
        text: format!(
            "FT.SEARCH {index} {} PARAMS 2 vec {blob}{sort}{ret} LIMIT 0 {k} DIALECT 2{comment}",
            quote_arg(&query)
        ),
        score_column: DISTANCE.into(),
        higher_is_closer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vectors::{FtField, FtVector};
    use dbine_driver::{ColumnFilter, FilterOp};

    fn target(kind: &str, name: &str) -> ObjectRef {
        ObjectRef {
            kind: kind.into(),
            schema: None,
            name: name.into(),
        }
    }

    fn req(v: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "v".into(),
            query: VectorQuery::Dense { values: v.to_vec() },
            k: 5,
            metric: None,
            threshold: None,
            filters: vec![],
            keywords: None,
            fusion: None,
            alpha: None,
            column_type: None,
            index: None,
            columns: vec![],
            column_types: vec![],
            keywords_column: None,
            server_version: None,
        }
    }

    fn field(name: &str, kind: &str, vector: Option<FtVector>) -> FtField {
        FtField {
            identifier: name.into(),
            attribute: name.into(),
            kind: kind.into(),
            vector,
            args: vec![],
        }
    }

    fn known(on_json: bool, ty: VType) -> Known {
        let mut k = Known::default();
        k.attach("h:6379");
        k.put_index(
            "h:6379",
            0,
            &FtIndex {
                name: "items".into(),
                on_json,
                prefixes: vec!["item:".into()],
                fields: vec![
                    field("cat", "TAG", None),
                    field(
                        "v",
                        "VECTOR",
                        Some(FtVector {
                            algorithm: "HNSW".into(),
                            ty,
                            dims: 2,
                            metric: "COSINE".into(),
                            params: vec![],
                        }),
                    ),
                ],
                ..Default::default()
            },
        );
        k
    }

    #[test]
    fn a_knn_search_with_the_blob_of_the_fields_type() {
        let k = known(false, VType::F32);
        let s = search(
            Server::Redis,
            &k,
            &target("index", "items"),
            &req(&[1.0, 0.5]),
        )
        .unwrap();
        assert_eq!(
            s.text,
            r#"FT.SEARCH items "*=>[KNN 5 @v $vec AS __distance]" PARAMS 2 vec "\x00\x00\x80?\x00\x00\x00?" SORTBY __distance LIMIT 0 5 DIALECT 2 # v: FLOAT32 [1,0.5]"#
        );
        assert_eq!(s.score_column, "__distance");
        assert!(!s.higher_is_closer);
        // The command parses back to the blob.
        let args = crate::command::parse_line(&s.text).unwrap();
        assert_eq!(args[6], VType::F32.encode(&[1.0, 0.5]));
        assert_eq!(args.len(), 14);
        // Another type, another blob.
        let k = known(false, VType::F16);
        let s = search(
            Server::Redis,
            &k,
            &target("index", "items"),
            &req(&[1.0, 0.5]),
        )
        .unwrap();
        assert!(
            s.text.contains(r#"PARAMS 2 vec "\x00<\x008""#),
            "{}",
            s.text
        );
        assert!(s.text.ends_with("# v: FLOAT16 [1,0.5]"), "{}", s.text);
    }

    #[test]
    fn valkey_neither_sorts_nor_thresholds() {
        let k = known(false, VType::F32);
        let s = search(
            Server::Valkey,
            &k,
            &target("index", "items"),
            &req(&[1.0, 0.5]),
        )
        .unwrap();
        assert_eq!(
            s.text,
            r#"FT.SEARCH items "*=>[KNN 5 @v $vec AS __distance]" PARAMS 2 vec "\x00\x00\x80?\x00\x00\x00?" LIMIT 0 5 DIALECT 2 # v: FLOAT32 [1,0.5]"#
        );
        let mut r = req(&[1.0, 0.5]);
        r.threshold = Some(0.1);
        assert!(search(Server::Valkey, &k, &target("index", "items"), &r).is_err());
        let mut r = req(&[1.0, 0.5]);
        r.k = VALKEY_KNN_MAX + 1;
        assert!(search(Server::Valkey, &k, &target("index", "items"), &r).is_err());
        let mut r = req(&[1.0, 0.5]);
        r.keywords = Some("x".into());
        assert!(search(Server::Valkey, &k, &target("index", "items"), &r).is_err());
    }

    #[test]
    fn a_threshold_is_a_range_query_sorted_by_distance() {
        let k = known(true, VType::F32);
        let mut r = req(&[1.0, 0.5]);
        r.threshold = Some(0.25);
        let s = search(Server::Dragonfly, &k, &target("index", "items"), &r).unwrap();
        assert_eq!(
            s.text,
            r#"FT.SEARCH items "@v:[VECTOR_RANGE 0.25 $vec]=>{$YIELD_DISTANCE_AS: __distance}" PARAMS 2 vec "\x00\x00\x80?\x00\x00\x00?" SORTBY __distance RETURN 3 cat v __distance LIMIT 0 5 DIALECT 2 # v: FLOAT32 [1,0.5]"#
        );
    }

    /// The index's attribute name is the server's (whoever created the
    /// index chose it): with a line break or a quote in it, the search is
    /// still one command, the comment included.
    #[test]
    fn an_attribute_name_stays_in_its_command() {
        let mut k = Known::default();
        k.attach("h:6379");
        let odd = "v\nPING\n#\" x";
        let mut v = field(
            "v",
            "VECTOR",
            Some(FtVector {
                algorithm: "HNSW".into(),
                ty: VType::F32,
                dims: 2,
                metric: "COSINE".into(),
                params: vec![],
            }),
        );
        v.attribute = odd.into();
        k.put_index(
            "h:6379",
            0,
            &FtIndex {
                name: "items".into(),
                on_json: false,
                prefixes: vec!["item:".into()],
                fields: vec![field("cat", "TAG", None), v],
                ..Default::default()
            },
        );
        let mut r = req(&[1.0, 0.5]);
        let mut texts = vec![
            search(Server::Redis, &k, &target("index", "items"), &r)
                .unwrap()
                .text,
        ];
        r.threshold = Some(0.5);
        texts.push(
            search(Server::Redis, &k, &target("index", "items"), &r)
                .unwrap()
                .text,
        );
        r.threshold = None;
        r.keywords = Some("shoes".into());
        texts.push(
            search(Server::Redis, &k, &target("index", "items"), &r)
                .unwrap()
                .text,
        );
        for text in texts {
            let placed = crate::command::parse_placed(&text).unwrap();
            assert_eq!(placed.len(), 1, "{text}");
            assert!(!text.contains('\n'), "{text}");
        }
    }

    #[test]
    fn keywords_make_it_a_hybrid_search() {
        let k = known(false, VType::F32);
        let mut r = req(&[1.0, 0.5]);
        r.keywords = Some("red shoes-x".into());
        let s = search(Server::Redis, &k, &target("index", "items"), &r).unwrap();
        assert_eq!(
            s.text,
            r#"FT.HYBRID items SEARCH "red | shoes\\-x" VSIM @v $vec KNN 2 K 5 COMBINE RRF 2 CONSTANT 60 LIMIT 0 5 LOAD 4 @__key @__score @cat @v PARAMS 2 vec "\x00\x00\x80?\x00\x00\x00?" # v: FLOAT32 [1,0.5]"#
        );
        assert_eq!(s.score_column, "__score");
        assert!(s.higher_is_closer);
        // The console reads the words back with their escape.
        let args = crate::command::parse_line(&s.text).unwrap();
        assert_eq!(args[3], b"red | shoes\\-x");
        r.fusion = Some(Fusion::Weighted);
        r.alpha = Some(0.7);
        let s = search(Server::Dragonfly, &k, &target("index", "items"), &r).unwrap();
        assert!(
            s.text
                .contains("COMBINE LINEAR 4 ALPHA 0.3 BETA 0.7 LIMIT 0 5 PARAMS 2 vec"),
            "{}",
            s.text
        );
        r.threshold = Some(0.5);
        assert!(search(Server::Redis, &k, &target("index", "items"), &r).is_err());
    }

    #[test]
    fn an_index_no_session_read_is_searched_as_float32() {
        let s = search(
            Server::Redis,
            &Known::default(),
            &target("index", "other idx"),
            &req(&[1.0]),
        )
        .unwrap();
        assert_eq!(
            s.text,
            r#"FT.SEARCH "other idx" "*=>[KNN 5 @v $vec AS __distance]" PARAMS 2 vec "\x00\x00\x80?" SORTBY __distance LIMIT 0 5 DIALECT 2 # v: FLOAT32 [1] (el tipo del campo no se leyó: FLOAT32)"#
        );
    }

    #[test]
    fn what_the_index_says_is_checked() {
        let k = known(false, VType::F32);
        // Another dimension than the field's.
        assert!(search(Server::Redis, &k, &target("index", "items"), &req(&[1.0])).is_err());
        let mut r = req(&[1.0, 0.5]);
        r.column = "cat".into();
        assert!(search(Server::Redis, &k, &target("index", "items"), &r).is_err());
        r.column = "nope".into();
        assert!(search(Server::Redis, &k, &target("index", "items"), &r).is_err());
        // No server filters, metrics, sparse or text queries.
        let mut r = req(&[1.0, 0.5]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::IsNull,
            values: vec![],
            sql: None,
        }];
        assert!(search(Server::Redis, &k, &target("index", "items"), &r).is_err());
        let mut r = req(&[1.0, 0.5]);
        r.metric = Some("cosine".into());
        assert!(search(Server::Redis, &k, &target("index", "items"), &r).is_err());
    }

    #[test]
    fn a_vector_set_is_searched_with_vsim() {
        let mut r = req(&[1.0, 0.0, 0.25]);
        let s = search(
            Server::Redis,
            &Known::default(),
            &target("key", "my set"),
            &r,
        )
        .unwrap();
        assert_eq!(
            s.text,
            r#"VSIM "my set" VALUES 3 1 0 0.25 WITHSCORES COUNT 5"#
        );
        assert_eq!(s.score_column, "score");
        assert!(s.higher_is_closer);
        r.threshold = Some(0.999);
        let s = search(Server::Redis, &Known::default(), &target("key", "s"), &r).unwrap();
        assert!(s.text.ends_with("COUNT 5 EPSILON 0.001"), "{}", s.text);
        r.threshold = Some(1.5);
        assert!(search(Server::Redis, &Known::default(), &target("key", "s"), &r).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("x".into());
        assert!(search(Server::Redis, &Known::default(), &target("key", "s"), &r).is_err());
        // Valkey and Dragonfly have no vector sets.
        for server in [Server::Valkey, Server::Dragonfly] {
            assert!(search(server, &Known::default(), &target("key", "s"), &req(&[1.0])).is_err());
        }
    }

    fn at(version: &str, mut r: VectorSearch) -> VectorSearch {
        r.server_version = Some(version.into());
        r
    }

    #[test]
    fn hybrid_search_needs_redis_8_4_or_dragonfly_1_39() {
        let k = known(false, VType::F32);
        let mut r = req(&[1.0, 0.5]);
        r.keywords = Some("shoes".into());
        let refusal =
            |server, r: &VectorSearch| match search(server, &k, &target("index", "items"), r) {
                Err(Error::Unsupported(m)) => m,
                other => panic!("{other:?}"),
            };
        assert_eq!(
            refusal(Server::Redis, &at("Redis 8.2.1", r.clone())),
            "hace falta Redis 8.4 o posterior para combinar palabras clave con la búsqueda vectorial (FT.HYBRID)"
        );
        assert!(
            refusal(Server::Redis, &at("Redis 7.4.2 (cluster)", r.clone())).contains("Redis 8.4")
        );
        assert!(
            refusal(Server::Dragonfly, &at("Dragonfly 1.38.1", r.clone()))
                .contains("Dragonfly 1.39")
        );
        for (server, v) in [
            (Server::Redis, "Redis 8.4.0"),
            (Server::Redis, "Redis 8.12.0 (cluster)"),
            (Server::Dragonfly, "Dragonfly 1.39.0"),
            (Server::Dragonfly, "Dragonfly 2.0.0"),
            (Server::Redis, "Redis "),
        ] {
            let s = search(server, &k, &target("index", "items"), &at(v, r.clone())).unwrap();
            assert!(s.text.starts_with("FT.HYBRID"), "{v}: {}", s.text);
        }
        // The plain KNN search runs on any of them.
        search(
            Server::Redis,
            &k,
            &target("index", "items"),
            &at("Redis 7.2.4", req(&[1.0, 0.5])),
        )
        .unwrap();
    }

    #[test]
    fn the_version_names_the_server() {
        let k = known(false, VType::F32);
        // A Redis connection to Dragonfly writes Dragonfly's hybrid search
        // (no LOAD: Dragonfly drops the key and score with it).
        let mut r = at("Dragonfly 2.0.0", req(&[1.0, 0.5]));
        r.keywords = Some("shoes".into());
        let s = search(Server::Redis, &k, &target("index", "items"), &r).unwrap();
        assert!(!s.text.contains(" LOAD "), "{}", s.text);
        // And one to Valkey, Valkey's KNN (no SORTBY).
        let s = search(
            Server::Redis,
            &k,
            &target("index", "items"),
            &at("Valkey 8.1.1", req(&[1.0, 0.5])),
        )
        .unwrap();
        assert!(!s.text.contains("SORTBY"), "{}", s.text);
        assert_eq!(
            server_of(Server::Valkey, &req(&[1.0])),
            (Server::Valkey, None)
        );
        assert_eq!(
            server_of(Server::Dragonfly, &at("Redis 8.4.0", req(&[1.0]))),
            (Server::Redis, Some("Redis 8.4.0"))
        );
    }

    #[test]
    fn a_vector_sets_threshold_follows_the_versions_epsilon() {
        let set = target("key", "s");
        let epsilon_at = |v: &str, t: f64| {
            let mut r = at(v, req(&[1.0]));
            r.threshold = Some(t);
            let s = search(Server::Redis, &Known::default(), &set, &r).unwrap();
            s.text.rsplit_once(" EPSILON ").unwrap().1.to_string()
        };
        let epsilon = |v: &str| epsilon_at(v, 0.8);
        // The distance itself: 8.0.0–8.0.3 and 8.2.0–8.2.1.
        for v in ["Redis 8.0.0", "Redis 8.0.3", "Redis 8.2.0", "Redis 8.2.1"] {
            assert_eq!(epsilon(v), "0.4", "{v}");
        }
        // Half of it: later ones, and an unknown version.
        for v in [
            "Redis 8.0.4",
            "Redis 8.2.2",
            "Redis 8.4.0",
            "Redis 8.12.0",
            "Redis ",
        ] {
            assert_eq!(epsilon(v), "0.2", "{v}");
        }
        // EPSILON 0 is refused: a threshold of 1 keeps float error.
        assert_eq!(epsilon_at("Redis 8.12.0", 1.0), "0.000001");
        assert_eq!(epsilon_at("Redis 8.2.1", 1.0), "0.000002");
    }
}
