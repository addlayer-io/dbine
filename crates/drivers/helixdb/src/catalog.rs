//! What HelixDB knows about a label beyond its rows: its indexes.
//!
//! HelixDB's HTTP API lists no labels and no indexes (Helix Cloud lists
//! active indexes only in its own dashboard and CLI). The driver finds them
//! by asking the server about each property it sees (see `probe`): a vector
//! or text search answers `index_not_found` without an index, the
//! dimension in `invalid_vector_dimension` and the tenant property in the
//! error of a search without one; a Cypher plan names the secondary index
//! it reads.

use crate::native::{obj, s, Entity};
use dbine_driver::vector::{metric, VectorIndex};
use dbine_driver::IndexDef;
use dbine_driver_elasticsearch::json::J;
use std::collections::BTreeMap;

/// A vector index's distance, as HelixDB spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Cosine,
    Euclidean,
    Manhattan,
}

impl Metric {
    pub fn helix(self) -> &'static str {
        match self {
            Metric::Cosine => "cosine",
            Metric::Euclidean => "euclidean",
            Metric::Manhattan => "manhattan",
        }
    }

    /// DBine's standard name (`vector::metric`).
    pub fn standard(self) -> &'static str {
        match self {
            Metric::Cosine => metric::COSINE,
            Metric::Euclidean => metric::L2,
            Metric::Manhattan => metric::L1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexKind {
    /// Equality lookups; `unique` only on nodes.
    Equality { unique: bool },
    /// Ranges and sorted reads, in one direction.
    Range { descending: bool },
    /// Nearest-neighbour search: HNSW with fixed settings.
    Vector {
        dims: u32,
        /// `None`: found, but its distance couldn't be told.
        metric: Option<Metric>,
        tenant: Option<String>,
    },
    /// BM25 full-text search.
    Text { tenant: Option<String> },
}

/// One index: over a label's top-level property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub entity: Entity,
    pub label: String,
    pub property: String,
    pub kind: IndexKind,
}

/// HNSW's fixed settings in HelixDB (docs: Vector indexes, "Index
/// structure"): queries and definitions can't change them.
pub const HNSW_M: &str = "16";
pub const HNSW_EF_CONSTRUCTION: &str = "200";

impl Index {
    /// Its name as HelixDB's plans spell it: `node_eq:Doc:title`,
    /// `node_range:Doc:year:Desc`, `node_vector:Doc:embedding`…
    pub fn name(&self) -> String {
        let e = self.entity.singular();
        let (l, p) = (&self.label, &self.property);
        match &self.kind {
            IndexKind::Equality { .. } => format!("{e}_eq:{l}:{p}"),
            IndexKind::Range { descending } => {
                format!(
                    "{e}_range:{l}:{p}:{}",
                    if *descending { "Desc" } else { "Asc" }
                )
            }
            IndexKind::Vector { .. } => format!("{e}_vector:{l}:{p}"),
            IndexKind::Text { .. } => format!("{e}_text:{l}:{p}"),
        }
    }

    /// The `spec` of `create_index` and `drop_index`.
    pub fn spec(&self) -> J {
        let base = |extra: Vec<(&str, J)>| {
            let mut fields = vec![
                ("label".to_string(), s(&self.label)),
                ("property".to_string(), s(&self.property)),
            ];
            fields.extend(extra.into_iter().map(|(k, v)| (k.to_string(), v)));
            J::Obj(fields)
        };
        let e = self.entity.singular();
        match &self.kind {
            IndexKind::Equality { unique } => {
                let extra = match self.entity {
                    Entity::Node => vec![("unique", J::Bool(*unique))],
                    Entity::Edge => vec![],
                };
                obj([(format!("{e}_equality").as_str(), base(extra))])
            }
            IndexKind::Range { descending } => obj([(
                format!("{e}_range").as_str(),
                base(vec![(
                    "direction",
                    s(if *descending { "desc" } else { "asc" }),
                )]),
            )]),
            IndexKind::Vector {
                dims,
                metric,
                tenant,
            } => {
                let mut extra = vec![
                    ("dimension", J::Num((*dims).into())),
                    ("metric", s(metric.unwrap_or(Metric::Euclidean).helix())),
                ];
                if let Some(t) = tenant {
                    extra.push(("tenant_property", s(t)));
                }
                obj([(format!("{e}_vector").as_str(), base(extra))])
            }
            IndexKind::Text { tenant } => {
                let extra = tenant.iter().map(|t| ("tenant_property", s(t))).collect();
                obj([(format!("{e}_text").as_str(), base(extra))])
            }
        }
    }

    /// As DBine's index definition: `kind` is the family (`equality`,
    /// `range`, `vector`, `text`), `options` its settings.
    pub fn index_def(&self) -> IndexDef {
        let mut options = BTreeMap::new();
        let (kind, unique, vector) = match &self.kind {
            IndexKind::Equality { unique } => ("equality", *unique, None),
            IndexKind::Range { descending } => {
                options.insert(
                    "direction".into(),
                    if *descending { "desc" } else { "asc" }.to_string(),
                );
                ("range", false, None)
            }
            IndexKind::Vector {
                dims,
                metric,
                tenant,
            } => {
                options.insert("dimension".into(), dims.to_string());
                if let Some(t) = tenant {
                    options.insert("tenant_property".into(), t.clone());
                }
                let mut params = BTreeMap::new();
                params.insert(dbine_driver::vector::param::M.into(), HNSW_M.into());
                params.insert(
                    dbine_driver::vector::param::EF_CONSTRUCTION.into(),
                    HNSW_EF_CONSTRUCTION.into(),
                );
                (
                    "vector",
                    false,
                    Some(VectorIndex {
                        algorithm: Some("hnsw".into()),
                        metric: metric.map(|m| m.standard().to_string()),
                        params,
                    }),
                )
            }
            IndexKind::Text { tenant } => {
                if let Some(t) = tenant {
                    options.insert("tenant_property".into(), t.clone());
                }
                ("text", false, None)
            }
        };
        IndexDef {
            name: self.name(),
            columns: vec![self.property.clone()],
            unique,
            kind: Some(kind.into()),
            options,
            vector,
            ..IndexDef::default()
        }
    }
}

/// A vector property of a label: what marks its result column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorSpec {
    pub property: String,
    pub dims: u32,
    pub metric: Option<Metric>,
}

/// The vector properties among `indexes`.
pub fn vector_specs(indexes: &[Index]) -> Vec<VectorSpec> {
    indexes
        .iter()
        .filter_map(|i| match &i.kind {
            IndexKind::Vector { dims, metric, .. } => Some(VectorSpec {
                property: i.property.clone(),
                dims: *dims,
                metric: *metric,
            }),
            _ => None,
        })
        .collect()
}

/// The dimension in `invalid_vector_dimension`'s message
/// (`… expected 3, got 1`).
pub fn expected_dimension(msg: &str) -> Option<u32> {
    let rest = &msg[msg.find("expected ")? + "expected ".len()..];
    rest.split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// The tenant property a search without one names (`… requires tenant
/// value for partition property 'tenant'`).
pub fn tenant_property(msg: &str) -> Option<String> {
    let rest = &msg[msg.find("partition property '")? + "partition property '".len()..];
    Some(rest[..rest.find('\'')?].to_string())
}

/// The secondary index a Cypher plan reads (`"index_id": "node_eq:L:p"`,
/// with `"uniqueness": "unique"` for a unique one), when it reads one of
/// `label`.`property`.
pub fn planned_index(plan: &J, label: &str, property: &str) -> Option<IndexKind> {
    fn walk(j: &J, out: &mut Vec<(String, Option<String>)>) {
        match j {
            J::Obj(fields) => {
                if let Some(J::Str(id)) = j.at(&["index", "index_id"]) {
                    let uniqueness = j.at(&["index", "uniqueness"]).map(J::text);
                    out.push((id.clone(), uniqueness));
                }
                fields.iter().for_each(|(_, v)| walk(v, out));
            }
            J::Arr(items) => items.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    walk(plan, &mut found);
    let eq = format!("node_eq:{label}:{property}");
    let range = format!("node_range:{label}:{property}:");
    found.into_iter().find_map(|(id, uniqueness)| {
        if id == eq {
            Some(IndexKind::Equality {
                unique: uniqueness.as_deref() == Some("unique"),
            })
        } else {
            id.strip_prefix(&range).map(|dir| IndexKind::Range {
                descending: dir.eq_ignore_ascii_case("desc"),
            })
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(entity: Entity, kind: IndexKind) -> Index {
        Index {
            entity,
            label: "Doc".into(),
            property: "p".into(),
            kind,
        }
    }

    #[test]
    fn specs_as_helixdb_writes_them() {
        assert_eq!(
            index(Entity::Node, IndexKind::Equality { unique: true })
                .spec()
                .compact(),
            r#"{"node_equality":{"label":"Doc","property":"p","unique":true}}"#
        );
        assert_eq!(
            index(Entity::Edge, IndexKind::Equality { unique: false })
                .spec()
                .compact(),
            r#"{"edge_equality":{"label":"Doc","property":"p"}}"#
        );
        assert_eq!(
            index(Entity::Node, IndexKind::Range { descending: true })
                .spec()
                .compact(),
            r#"{"node_range":{"label":"Doc","property":"p","direction":"desc"}}"#
        );
        assert_eq!(
            index(
                Entity::Edge,
                IndexKind::Vector {
                    dims: 3,
                    metric: Some(Metric::Cosine),
                    tenant: Some("t".into())
                }
            )
            .spec()
            .compact(),
            r#"{"edge_vector":{"label":"Doc","property":"p","dimension":3,"metric":"cosine","tenant_property":"t"}}"#
        );
        assert_eq!(
            index(Entity::Node, IndexKind::Text { tenant: None })
                .spec()
                .compact(),
            r#"{"node_text":{"label":"Doc","property":"p"}}"#
        );
    }

    #[test]
    fn names_and_definitions() {
        let v = index(
            Entity::Node,
            IndexKind::Vector {
                dims: 3,
                metric: Some(Metric::Manhattan),
                tenant: None,
            },
        );
        assert_eq!(v.name(), "node_vector:Doc:p");
        let def = v.index_def();
        assert_eq!(def.kind.as_deref(), Some("vector"));
        let vi = def.vector.unwrap();
        assert_eq!(vi.metric.as_deref(), Some("l1"));
        assert_eq!(vi.algorithm.as_deref(), Some("hnsw"));
        assert_eq!(vi.params.get("m").map(String::as_str), Some("16"));
        assert_eq!(
            index(Entity::Node, IndexKind::Range { descending: true }).name(),
            "node_range:Doc:p:Desc"
        );
    }

    #[test]
    fn probe_messages() {
        assert_eq!(
            expected_dimension("db error: Invalid vector dimension: expected 1536, got 1"),
            Some(1536)
        );
        assert_eq!(expected_dimension("other"), None);
        assert_eq!(
            tenant_property("db error: Query error: vector search for D:e requires tenant value for partition property 'org_id'"),
            Some("org_id".into())
        );
    }

    #[test]
    fn plans_name_their_index() {
        let plan = J::parse(r#"{"operators":[{"graph":{"sources":[{"access":{"steps":[{"op":{"access":{"plan":{"node":{"unique":{"lookup":{"index":{"index_id":"node_eq:Doc:title","uniqueness":"unique"}}}}}}}}]}}]}}]}"#).unwrap();
        assert_eq!(
            planned_index(&plan, "Doc", "title"),
            Some(IndexKind::Equality { unique: true })
        );
        assert_eq!(planned_index(&plan, "Doc", "other"), None);
        let plan =
            J::parse(r#"{"x":{"range_index":{"index":{"index_id":"node_range:Doc:n:Desc"}}}}"#)
                .unwrap();
        assert_eq!(
            planned_index(&plan, "Doc", "n"),
            Some(IndexKind::Range { descending: true })
        );
    }
}
