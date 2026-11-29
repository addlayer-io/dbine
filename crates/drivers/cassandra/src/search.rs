//! The vector search (`Driver::vector_search`, docs/vectors.md) in CQL:
//! `ORDER BY v ANN OF […] LIMIT k` over the column's vector index (SAI on
//! Cassandra 5 and Astra DB, `vector_index` on ScyllaDB, which needs its
//! Vector Store service), with the row's similarity by the index's own
//! function (`similarity_cosine`, `similarity_euclidean`,
//! `similarity_dot_product`, all 0 to 1, higher is closer): the ANN order is
//! the index's, so the score must be too.
//!
//! CQL can't select `*` next to a function, so the query names the table's
//! columns. Neither they nor the index's similarity are in a search
//! request: they come from what the sessions read last ([`note`]), by
//! table. A `SELECT *` whose result has a vector column notes the table's
//! columns (the result's) and its vector indexes' similarity.
//!
//! The grid's filters are its WHERE: Cassandra takes only columns with an
//! SAI index next to ANN (the server says which aren't), ScyllaDB 2026.1
//! the vector index's filter columns. No threshold: CQL has no subquery and
//! doesn't filter by a function. `LIMIT` goes up to 1,000 on Cassandra.
//!
//! Apache Cassandra before 5.0 (by the request's server version) has no
//! vector type, SAI or similarity functions: refused with the version
//! needed. ScyllaDB's vector search depends on its Vector Store service, not
//! on a version the request can tell, and isn't checked.

use crate::cql::{ident, qualified};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorQuery, VectorSearch, VectorSearchScript, VectorSearchSpec,
};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Cassandra: "Use of ANN OF in an ORDER BY clause requires a LIMIT that is
/// not greater than 1000".
const MAX_K: u32 = 1_000;

pub(crate) fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        filters: true,
        max_k: MAX_K,
        ..Default::default()
    }
}

/// What a search needs of a table: its columns, in order, and each vector
/// column's index similarity (a standard metric).
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Table {
    pub columns: Vec<String>,
    pub similarity: HashMap<String, String>,
}

type Notes = HashMap<(String, String), (Instant, Table)>;

fn notes() -> &'static Mutex<Notes> {
    static NOTES: OnceLock<Mutex<Notes>> = OnceLock::new();
    NOTES.get_or_init(Default::default)
}

/// How long a noted table is used (a later `SELECT *` of it replaces it).
const NOTE_TTL: Duration = Duration::from_secs(12 * 60 * 60);

/// Notes `keyspace.table` as a session read it (process-wide, the last
/// read wins).
pub(crate) fn note(keyspace: &str, table: &str, t: Table) {
    if let Ok(mut m) = notes().lock() {
        m.retain(|_, (at, _)| at.elapsed() < NOTE_TTL);
        m.insert(
            (keyspace.to_string(), table.to_string()),
            (Instant::now(), t),
        );
    }
}

/// The noted table: of `keyspace` when the target names it, else the
/// latest read of a table of that name.
fn noted(keyspace: Option<&str>, table: &str) -> Option<Table> {
    let m = notes().lock().ok()?;
    m.iter()
        .filter(|((ks, t), (at, _))| {
            t == table && keyspace.is_none_or(|k| k == ks) && at.elapsed() < NOTE_TTL
        })
        .max_by_key(|(_, (at, _))| *at)
        .map(|(_, (_, t))| t.clone())
}

/// A statement whose result has every column of its table: `SELECT *`.
pub(crate) fn selects_all(stmt: &str) -> bool {
    let lower = stmt.trim_start().to_ascii_lowercase();
    lower
        .strip_prefix("select")
        .is_some_and(|r| r.starts_with(char::is_whitespace) && r.trim_start().starts_with('*'))
}

/// Apache Cassandra before 5.0 (the vector type, SAI's `ANN OF` and the
/// similarity functions are 5.0's), from the request's server version:
/// `Apache Cassandra 4.1.5` → `4.1.5`. Only Apache's own three-part
/// versions: DataStax Enterprise and Astra DB, which have vector search,
/// report a Cassandra-compatible `4.0.0.6816`; ScyllaDB's are its own.
fn before_cassandra_5(req: &VectorSearch) -> Option<&str> {
    let version = req
        .server_version
        .as_deref()?
        .trim()
        .strip_prefix("Apache Cassandra ")?
        .split_whitespace()
        .next()?;
    let release = version.split(['-', '+']).next()?;
    let parts: Vec<u32> = release
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    (parts.len() <= 3 && parts.first().is_some_and(|m| *m < 5)).then_some(version)
}

/// The search as CQL. `filtered` adds the grid's filters to a
/// `SELECT … FROM t` (the driver's `filtered_browse`, which ends it with
/// `ALLOW FILTERING;`).
pub(crate) fn search(
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    if let Some(v) = before_cassandra_5(req) {
        return Err(Error::Unsupported(format!(
            "la búsqueda vectorial (ANN OF con un índice SAI) necesita Cassandra 5.0 o posterior; este servidor es {v}"
        )));
    }
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "este motor busca solo con vectores de números".into(),
        ));
    };
    // The request's columns and index (the app's describe) first; the
    // session's last `SELECT *` of the table otherwise.
    let table = if req.columns.is_empty() {
        noted(target.schema(), &target.name)
    } else {
        let mut similarity = noted(target.schema(), &target.name)
            .map(|t| t.similarity)
            .unwrap_or_default();
        if let Some(m) = req.index.as_ref().and_then(|i| i.metric.clone()) {
            similarity.insert(req.column.clone(), m);
        }
        Some(Table {
            columns: req.columns.clone(),
            similarity,
        })
    }
    .ok_or_else(|| {
        Error::Query(format!(
            "DBine no conoce las columnas de «{}»: abrí la tabla (SELECT *) y volvé a buscar",
            target.name
        ))
    })?;
    if !table.columns.contains(&req.column) {
        return Err(Error::Query(format!(
            "«{}» no es una columna de «{}»",
            req.column, target.name
        )));
    }
    let function = match table
        .similarity
        .get(&req.column)
        .map_or(metric::COSINE, String::as_str)
    {
        metric::L2 => "similarity_euclidean",
        metric::IP => "similarity_dot_product",
        _ => "similarity_cosine",
    };
    // The score's name, not one of the table's columns.
    let score = ["score", "similarity", "vector_score"]
        .into_iter()
        .find(|s| !table.columns.iter().any(|c| c == s))
        .unwrap_or("vector_similarity");
    let col = ident(&req.column);
    let vector = cql_vector(values);
    let columns: Vec<String> = table.columns.iter().map(|c| ident(c)).collect();
    let base = format!(
        "SELECT {}, {function}({col}, {vector}) AS {score} FROM {}",
        columns.join(", "),
        qualified(target.schema(), &target.name)
    );
    let ann = format!("ORDER BY {col} ANN OF {vector} LIMIT {}", req.k);
    let text = if req.filters.is_empty() {
        format!("{base} {ann};")
    } else {
        let q = filtered(&base)?;
        let body = q.trim_end().trim_end_matches(';').trim_end();
        match body.strip_suffix("ALLOW FILTERING") {
            Some(head) => format!("{}\n{ann} ALLOW FILTERING;", head.trim_end()),
            None => format!("{body}\n{ann};"),
        }
    };
    Ok(VectorSearchScript {
        text,
        score_column: score.into(),
        higher_is_closer: true,
    })
}

/// A vector literal with its numbers as floats (`[1.0, 0.0, 0.5]`), as cqlsh
/// writes them.
fn cql_vector(values: &[f64]) -> String {
    let parts: Vec<String> = values
        .iter()
        .map(|v| {
            let t = v.to_string();
            if t.contains(['.', 'e', 'E']) {
                t
            } else {
                format!("{t}.0")
            }
        })
        .collect();
    format!("[{}]", parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp};
    use serde_json::json;

    fn target(ks: Option<&str>, name: &str) -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: ks.map(str::to_string),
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

    fn table(columns: &[&str], sim: &[(&str, &str)]) -> Table {
        Table {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            similarity: sim
                .iter()
                .map(|(c, m)| (c.to_string(), m.to_string()))
                .collect(),
        }
    }

    fn filtered(base: &str) -> Result<String> {
        crate::ddl::filtered_browse(
            base,
            &[ColumnFilter {
                column: "cat".into(),
                op: FilterOp::Eq,
                values: vec![json!("b")],
                sql: None,
            }],
        )
    }

    #[test]
    fn ann_over_the_noted_columns_scored_by_the_indexs_function() {
        note(
            "shop",
            "vs_items",
            table(&["id", "cat", "v"], &[("v", "cosine")]),
        );
        let s = search(
            &target(Some("shop"), "vs_items"),
            &req(&[1.0, 0.0, 0.5]),
            &filtered,
        )
        .unwrap();
        assert_eq!(
            s.text,
            "SELECT id, cat, v, similarity_cosine(v, [1.0, 0.0, 0.5]) AS score FROM shop.vs_items ORDER BY v ANN OF [1.0, 0.0, 0.5] LIMIT 5;"
        );
        assert_eq!(s.score_column, "score");
        assert_eq!(crate::cql::first_write(std::slice::from_ref(&s.text)), None);
        assert!(s.higher_is_closer);
        // The index's similarity, whatever the request; a `score` column
        // of the table keeps its name.
        note(
            "shop",
            "vs_dot",
            table(&["id", "score", "v"], &[("v", "ip")]),
        );
        let s = search(&target(None, "vs_dot"), &req(&[1.0]), &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT id, score, v, similarity_dot_product(v, [1.0]) AS similarity FROM vs_dot ORDER BY v ANN OF [1.0] LIMIT 5;"
        );
        assert_eq!(s.score_column, "similarity");
        note("shop", "vs_l2", table(&["id", "v"], &[("v", "l2")]));
        let s = search(&target(None, "vs_l2"), &req(&[1.0]), &filtered).unwrap();
        assert!(
            s.text.contains("similarity_euclidean(v, [1.0])"),
            "{}",
            s.text
        );
    }

    #[test]
    fn filters_go_before_the_ann_order() {
        note(
            "shop",
            "vs_f",
            table(&["id", "cat", "v"], &[("v", "cosine")]),
        );
        let mut r = req(&[1.0]);
        r.filters = vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![json!("b")],
            sql: None,
        }];
        let s = search(&target(Some("shop"), "vs_f"), &r, &filtered).unwrap();
        assert_eq!(
            s.text,
            "SELECT id, cat, v, similarity_cosine(v, [1.0]) AS score FROM shop.vs_f\nWHERE cat = fromJson('\"b\"')\nORDER BY v ANN OF [1.0] LIMIT 5 ALLOW FILTERING;"
        );
        assert_eq!(crate::cql::first_write(std::slice::from_ref(&s.text)), None);
    }

    #[test]
    fn an_unread_table_a_wrong_column_or_a_threshold_is_said() {
        let e = search(&target(None, "vs_never"), &req(&[1.0]), &filtered)
            .unwrap_err()
            .to_string();
        assert!(e.contains("«vs_never»"), "{e}");
        note("shop", "vs_cols", table(&["id", "v"], &[]));
        let mut r = req(&[1.0]);
        r.column = "w".into();
        assert!(search(&target(None, "vs_cols"), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.threshold = Some(0.5);
        assert!(search(&target(None, "vs_cols"), &r, &filtered).is_err());
        let mut r = req(&[1.0]);
        r.k = 1001;
        assert!(search(&target(None, "vs_cols"), &r, &filtered).is_err());
        // Another keyspace's table of the same name isn't this one.
        assert!(search(&target(Some("other"), "vs_cols"), &req(&[1.0]), &filtered).is_err());
    }

    #[test]
    fn only_select_star_notes_columns() {
        assert!(selects_all("SELECT * FROM t LIMIT 5;"));
        assert!(selects_all("  select\n* from ks.t"));
        assert!(!selects_all("SELECT id, v FROM t"));
        assert!(!selects_all("SELECT JSON * FROM t"));
        assert!(!selects_all("selector"));
    }

    #[test]
    fn vectors_are_written_as_floats() {
        assert_eq!(
            cql_vector(&[1.0, -2.5, 0.0, 1e-7]),
            "[1.0, -2.5, 0.0, 0.0000001]"
        );
    }

    /// Columns and the index's similarity from the request need no earlier
    /// read of the table.
    #[test]
    fn the_request_columns_and_index_need_no_earlier_read() {
        let mut r = req(&[1.0, 0.0]);
        r.columns = vec!["id".into(), "v".into()];
        r.index = Some(dbine_driver::SearchIndex {
            name: Some("ix_v".into()),
            metric: Some("l2".into()),
            algorithm: None,
        });
        let s = search(
            &target(Some("ks"), "never_read"),
            &r,
            &|q| Ok(q.to_string()),
        )
        .unwrap();
        assert!(
            s.text.starts_with(
                "SELECT id, v, similarity_euclidean(v, [1.0, 0.0]) AS score FROM ks.never_read"
            ),
            "{}",
            s.text
        );
    }

    #[test]
    fn apache_cassandra_before_5_is_refused_with_the_version() {
        let mut r = req(&[1.0, 0.0]);
        r.columns = vec!["id".into(), "v".into()];
        let t = target(Some("ks"), "t");
        for (v, ok) in [
            (None, true),
            (Some("Apache Cassandra 5.0.4"), true),
            (Some("Apache Cassandra 5.1-SNAPSHOT"), true),
            (Some("Apache Cassandra 4.1.5"), false),
            (Some("Apache Cassandra 3.11.17"), false),
            (Some("Apache Cassandra 4.0-rc2"), false),
            // DSE / Astra DB (vector search on a 4.0-compatible version).
            (Some("Apache Cassandra 4.0.0.6816"), true),
            (Some("ScyllaDB 2025.3.1"), true),
            (Some("Apache Cassandra "), true),
        ] {
            r.server_version = v.map(str::to_string);
            let got = search(&t, &r, &|q| Ok(q.to_string()));
            assert_eq!(got.is_ok(), ok, "{v:?}: {got:?}");
            if let Err(e) = got {
                assert!(e.to_string().contains("Cassandra 5.0 o posterior"), "{e}");
            }
        }
    }
}
