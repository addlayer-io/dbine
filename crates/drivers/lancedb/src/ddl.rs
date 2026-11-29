//! The table designer and the DDL it runs: `CREATE TABLE` with LanceDB's
//! types (vectors as `FLOAT[n]`), the unenforced primary key, and a
//! `CREATE INDEX … USING … WITH (…)` per index (see `index`).

use crate::index;
use crate::types;
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::vector::{metric, param};
use dbine_driver::{
    kinds, DdlParts, DesignerSpec, Error, IndexDef, Result, TableSchema, VectorIndexSpec,
    VectorParamSpec,
};

fn q(name: &str) -> String {
    quote_ident(Quote::Double, name)
}

/// The algorithms the designer offers, as `USING` names them in lower case.
pub const ALGORITHMS: &[&str] = &[
    "ivf_hnsw_sq",
    "ivf_pq",
    "ivf_hnsw_pq",
    "ivf_hnsw_flat",
    "ivf_flat",
    "ivf_sq",
    "ivf_rq",
];

pub fn designer() -> DesignerSpec {
    let p =
        |key: &'static str, algorithms: &[&'static str], default: &'static str| VectorParamSpec {
            key,
            algorithms: algorithms.to_vec(),
            default,
        };
    DesignerSpec {
        kind: kinds::TABLE,
        label: "Nueva tabla",
        data_types: vec![
            "BIGINT",
            "INT",
            "SMALLINT",
            "TINYINT",
            "UBIGINT",
            "DOUBLE",
            "FLOAT",
            "BOOLEAN",
            "VARCHAR",
            "BINARY",
            "DATE",
            "TIMESTAMP",
            "DECIMAL(18,2)",
            "FLOAT[768]",
            "FLOAT16[768]",
            "DOUBLE[768]",
            "UTINYINT[32]",
            "VARCHAR[]",
            "STRUCT(a INT, b VARCHAR)",
        ],
        schemas: false,
        // LanceDB's unenforced primary key: one column, NOT NULL.
        primary_key: true,
        auto_increment: false,
        defaults: false,
        nullability: true,
        comments: false,
        indexes: true,
        foreign_keys: false,
        column_options: Vec::new(),
        table_options: Vec::new(),
        columns_required: true,
        vector_indexes: Some(VectorIndexSpec {
            algorithms: ALGORITHMS.to_vec(),
            metrics: vec![metric::L2, metric::COSINE, metric::IP, metric::HAMMING],
            params: vec![
                p(param::LISTS, &[], ""),
                p(
                    param::M,
                    &["ivf_hnsw_sq", "ivf_hnsw_pq", "ivf_hnsw_flat"],
                    "20",
                ),
                p(
                    param::EF_CONSTRUCTION,
                    &["ivf_hnsw_sq", "ivf_hnsw_pq", "ivf_hnsw_flat"],
                    "300",
                ),
                p("num_sub_vectors", &["ivf_pq", "ivf_hnsw_pq"], ""),
                p("num_bits", &["ivf_pq", "ivf_hnsw_pq", "ivf_rq"], "8"),
            ],
            filter_columns: false,
        }),
    }
}

/// An index of the designer (or of schema compare) as `CREATE INDEX`.
pub fn index_text(table: &str, ix: &IndexDef) -> Result<String> {
    let mut params: Vec<(String, String)> = Vec::new();
    let kind = match &ix.vector {
        Some(v) => {
            let alg = v
                .algorithm
                .as_deref()
                .filter(|a| !a.trim().is_empty())
                .unwrap_or(ALGORITHMS[0])
                .to_ascii_uppercase();
            if !index::VECTOR_TYPES.contains(&alg.as_str()) {
                return Err(Error::Query(format!(
                    "LanceDB no tiene el índice vectorial «{alg}»: {}",
                    index::VECTOR_TYPES.join(", ")
                )));
            }
            if let Some(m) = v.metric.as_deref().filter(|m| !m.trim().is_empty()) {
                params.push(("metric".into(), index::lance_metric(m)?.into()));
            }
            for (k, val) in &v.params {
                if val.trim().is_empty() {
                    continue;
                }
                let k = match k.as_str() {
                    param::LISTS => "num_partitions",
                    other => other,
                };
                params.push((k.to_string(), val.trim().to_string()));
            }
            Some(alg)
        }
        None => {
            for (k, v) in &ix.options {
                if !v.trim().is_empty() {
                    params.push((k.clone(), v.trim().to_string()));
                }
            }
            ix.kind
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_ascii_uppercase)
        }
    };
    if ix.unique {
        return Err(Error::Query(format!(
            "{}: LanceDB no tiene índices únicos.",
            ix.name
        )));
    }
    // The builder checks the type and its parameters now, not at run time.
    index::builder(kind.as_deref(), &params)?;
    let info = index::IndexInfo {
        name: ix.name.clone(),
        columns: ix.columns.clone(),
        kind: kind.unwrap_or_default(),
        params: params.into_iter().collect(),
        indexed_rows: None,
        unindexed_rows: None,
    };
    let text = index::create_text(table, &info);
    // No type: LanceDB picks one for the column (`USING` left out).
    Ok(text
        .replace(" USING ;", ";")
        .replace(" USING  WITH", " WITH"))
}

/// The table's DDL: DROP, CREATE TABLE (columns, primary key) and its
/// indexes. LanceDB has no foreign keys, comments or defaults.
pub fn table_ddl(t: &TableSchema, parts: DdlParts) -> Result<String> {
    let name = q(&t.name);
    let mut out: Vec<String> = Vec::new();
    if parts.drop {
        out.push(format!(
            "DROP TABLE {}{name};",
            if parts.if_exists { "IF EXISTS " } else { "" }
        ));
    }
    if parts.create {
        let pk: Vec<String> = t
            .primary_key
            .as_ref()
            .map(|k| k.columns.clone())
            .unwrap_or_default();
        if pk.len() > 1 {
            return Err(Error::Query(
                "LanceDB tiene clave primaria de una sola columna.".into(),
            ));
        }
        let mut lines = Vec::new();
        for c in &t.columns {
            let dt = types::parse_type(&c.data_type)
                .map_err(|e| Error::Query(format!("{}: {e}", c.name)))?;
            let mut l = format!("    {} {}", q(&c.name), types::type_text(&dt));
            if !c.nullable || pk.contains(&c.name) {
                l.push_str(" NOT NULL");
            }
            lines.push(l);
        }
        if let Some(k) = pk.first() {
            lines.push(format!("    PRIMARY KEY ({})", q(k)));
        }
        if lines.is_empty() {
            return Err(Error::Query(
                "Una tabla necesita al menos una columna.".into(),
            ));
        }
        out.push(format!(
            "CREATE TABLE {}{name} (\n{}\n);",
            if parts.if_exists && !parts.drop {
                "IF NOT EXISTS "
            } else {
                ""
            },
            lines.join(",\n")
        ));
    }
    if parts.indexes {
        for ix in &t.indexes {
            out.push(index_text(&t.name, ix)?);
        }
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnDef, KeyDef, VectorIndex};
    use std::collections::BTreeMap;

    fn table() -> TableSchema {
        let col = |n: &str, t: &str, null: bool| ColumnDef {
            name: n.into(),
            data_type: t.into(),
            nullable: null,
            ..Default::default()
        };
        TableSchema {
            kind: "table".into(),
            name: "docs".into(),
            columns: vec![
                col("id", "bigint", true),
                col("title", "text", true),
                col("vec", "float[3]", true),
            ],
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            indexes: vec![
                IndexDef {
                    name: "vec_idx".into(),
                    columns: vec!["vec".into()],
                    vector: Some(VectorIndex {
                        algorithm: Some("ivf_hnsw_sq".into()),
                        metric: Some("ip".into()),
                        params: [
                            ("m".to_string(), "16".to_string()),
                            ("lists".to_string(), "4".to_string()),
                        ]
                        .into_iter()
                        .collect(),
                    }),
                    ..Default::default()
                },
                IndexDef {
                    name: "title_idx".into(),
                    columns: vec!["title".into()],
                    kind: Some("fts".into()),
                    options: BTreeMap::from([("with_position".into(), "true".into())]),
                    ..Default::default()
                },
                IndexDef {
                    name: "id_idx".into(),
                    columns: vec!["id".into()],
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn the_designer_writes_lancedb_sql() {
        let all = DdlParts {
            drop: false,
            if_exists: false,
            create: true,
            indexes: true,
            foreign_keys: true,
        };
        assert_eq!(
            table_ddl(&table(), all).unwrap(),
            "CREATE TABLE \"docs\" (\n    \"id\" BIGINT NOT NULL,\n    \"title\" VARCHAR,\n    \"vec\" FLOAT[3],\n    PRIMARY KEY (\"id\")\n);\n\
CREATE INDEX \"vec_idx\" ON \"docs\" (\"vec\") USING IVF_HNSW_SQ WITH (metric = 'dot', m = 16, num_partitions = 4);\n\
CREATE INDEX \"title_idx\" ON \"docs\" (\"title\") USING FTS WITH (with_position = true);\n\
CREATE INDEX \"id_idx\" ON \"docs\" (\"id\");"
        );
        // Every statement parses as the console's.
        for s in table_ddl(&table(), all).unwrap().split(";\n") {
            assert!(crate::stmt::parse(s).is_ok(), "{s}");
        }
    }

    #[test]
    fn what_lance_lacks_is_refused_with_the_reason() {
        let mut t = table();
        t.primary_key = Some(KeyDef {
            name: None,
            columns: vec!["id".into(), "title".into()],
        });
        assert!(table_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
        let mut t = table();
        t.indexes[0].vector.as_mut().unwrap().algorithm = Some("diskann".into());
        assert!(table_ddl(
            &t,
            DdlParts {
                indexes: true,
                ..Default::default()
            }
        )
        .is_err());
        let mut t = table();
        t.indexes[2].unique = true;
        assert!(table_ddl(
            &t,
            DdlParts {
                indexes: true,
                ..Default::default()
            }
        )
        .is_err());
        let mut t = table();
        t.columns[1].data_type = "geometry".into();
        assert!(table_ddl(
            &t,
            DdlParts {
                create: true,
                ..Default::default()
            }
        )
        .is_err());
    }
}
