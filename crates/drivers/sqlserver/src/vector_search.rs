//! The vector search ("Buscar similares", the search panel) on SQL Server
//! 2025 and Azure SQL.
//!
//! Through the column's DiskANN index when the request names one that
//! measures with the metric searched: `VECTOR_SEARCH`. `SIMILAR_TO` takes
//! only a variable or a column, so the query vector is a one-row table's
//! column the search is applied to (`CROSS APPLY`): one `SELECT`, which the
//! read-only guard takes as a read and a chart's `GROUP BY` can wrap, where
//! a `DECLARE` would be neither. `VECTOR_SEARCH` fails without an index of
//! that metric on the column
//! (Msg 42227), so the request's index decides, and the two index
//! generations take different forms:
//!
//! - **SQL Server 2025** (the earlier index version, a preview feature):
//!   `TOP_N = k` inside the call, and the `WHERE` filters the `k` found
//!   (post-filtering: a grid filter could leave fewer than `k`, or none, of
//!   the rows that match it). With the grid's filters the search is exact.
//!   `SELECT TOP (k) WITH APPROXIMATE` doesn't parse there (Msg 102).
//! - **Azure SQL** (version 3 indexes): `SELECT TOP (k) WITH APPROXIMATE`
//!   with no `TOP_N` (which fails with Msg 42274), the `WHERE` applied while
//!   searching (iterative filtering), so the grid's filters go in too.
//!   Microsoft's documentation, not checked against a server.
//!
//! Otherwise an exact k-nearest search with `VECTOR_DISTANCE` (every row
//! scanned), with the grid's filters applied before the nearest are taken.
//!
//! The query vector is in the column's element when the request knows it
//! (`vector(n, float16)`): SQL Server compares only vectors of one base
//! type (Msg 42243) and converts neither way (Msg 42238).

use crate::variant::Variant;
use dbine_driver::functions::version_numbers;
use dbine_driver::sql::{qualified_name, quote_ident, Quote};
use dbine_driver::vector::metric;
use dbine_driver::{
    Error, ObjectRef, Result, VectorElement, VectorQuery, VectorSearch, VectorSearchScript,
    VectorSearchSpec,
};

/// The search's score column: `VECTOR_DISTANCE` is a distance (`dot` is
/// the negative dot product), lower is closer; `VECTOR_SEARCH` names its
/// own the same.
const SCORE: &str = "distance";

/// What the search offers: the three distances of `VECTOR_DISTANCE`, a
/// threshold and the grid's filters, all in the WHERE.
pub(crate) fn spec() -> VectorSearchSpec {
    VectorSearchSpec {
        metrics: [metric::COSINE, metric::L2, metric::IP]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// `VECTOR_DISTANCE`'s (and `VECTOR_SEARCH`'s) name of a metric.
fn distance_name(m: &str) -> Option<&'static str> {
    Some(match m {
        metric::COSINE => "cosine",
        metric::L2 => "euclidean",
        metric::IP => "dot",
        _ => return None,
    })
}

/// How a server searches through a DiskANN index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ann {
    /// SQL Server 2025: `TOP_N = k` in the call, predicates after it.
    TopN,
    /// Azure SQL: `SELECT TOP (k) WITH APPROXIMATE`, predicates during it.
    Approximate,
}

/// The server's kind of index search, from the session's version (`@@VERSION`'s
/// first line: `Microsoft SQL Server 2025 (RTM-CU11) … - 17.0.5065.9`,
/// `Microsoft SQL Azure (RTM) - 12.0.2000.8`), else the driver's variant.
/// A SQL Server older than 2025 has no vectors: refused with the release
/// needed. An unreadable version is taken as new enough.
fn ann(variant: Variant, version: Option<&str>) -> Result<Ann> {
    let Some(v) = version.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(if variant == Variant::AzureSql {
            Ann::Approximate
        } else {
            Ann::TopN
        });
    };
    if v.to_ascii_lowercase().contains("sql azure") {
        return Ok(Ann::Approximate);
    }
    // The release year (`SQL Server 2022`), else the major version (16).
    let old = match version_numbers(v).first() {
        Some(&y) if y >= 2000 => y < 2025,
        Some(&major) => major < 17,
        None => false,
    };
    if old {
        return Err(Error::Unsupported(
            "hace falta SQL Server 2025 o posterior para la búsqueda vectorial".into(),
        ));
    }
    Ok(if variant == Variant::AzureSql {
        Ann::Approximate
    } else {
        Ann::TopN
    })
}

/// The metric of the column's DiskANN index as the request carries it
/// (standard names; SQL Server's own read too), `None` when the request
/// names no index, another kind, or none whose metric is known.
fn index_metric(req: &VectorSearch) -> Option<String> {
    let ix = req.index.as_ref()?;
    // SQL Server's only kind of vector index; an unread kind is that one.
    let diskann = ix
        .algorithm
        .as_deref()
        .is_none_or(|a| a.trim().eq_ignore_ascii_case("diskann"));
    if !diskann {
        return None;
    }
    ix.metric.as_deref().map(crate::vector::metric_of)
}

/// The grid's filters as a WHERE condition, with the driver's quoting and
/// literals (`filtered`: its `filtered_browse`); `None` without filters.
fn filter_condition(
    table: &str,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<Option<String>> {
    if req.filters.is_empty() {
        return Ok(None);
    }
    let base = format!("SELECT *\nFROM {table}");
    let q = filtered(&base)?;
    q.strip_prefix(&base)
        .and_then(|r| r.strip_prefix("\nWHERE "))
        .map(|c| Some(c.to_string()))
        .ok_or_else(|| {
            Error::Unsupported("no se pudo agregar el filtro a la búsqueda vectorial".into())
        })
}

/// The search as T-SQL: through the column's DiskANN index where it serves
/// the search (see the module), else the table's rows with their distance
/// to the query vector, computed once in a `CROSS APPLY` so the threshold
/// and the order use it by name.
pub(crate) fn script(
    variant: Variant,
    target: &ObjectRef,
    req: &VectorSearch,
    filtered: &dyn Fn(&str) -> Result<String>,
) -> Result<VectorSearchScript> {
    req.check(&spec())?;
    let VectorQuery::Dense { values } = &req.query else {
        return Err(Error::Unsupported(
            "SQL Server busca solo con vectores de números".into(),
        ));
    };
    let ann = ann(variant, req.server_version.as_deref())?;
    let indexed = index_metric(req);
    let m = req
        .metric
        .as_deref()
        .or(indexed.as_deref())
        .unwrap_or(metric::COSINE);
    let name = distance_name(m)
        .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
    let table = qualified_name(Quote::Bracket, target.schema(), &target.name);
    let col = quote_ident(Quote::Bracket, &req.column);
    let literal = req.dense_literal().unwrap_or_default().replace('\'', "''");
    // The column's element when the request knows it (SQL Server converts
    // neither float16 nor float32 into the other).
    let ty = match req.column_type.as_ref().map(|t| t.element) {
        Some(VectorElement::F16) => format!("vector({}, float16)", values.len()),
        _ => format!("vector({})", values.len()),
    };
    let score = quote_ident(Quote::Bracket, SCORE);
    let filter = filter_condition(&table, req, filtered)?;
    // The index serves the metric; SQL Server 2025's filters after it.
    let through_index =
        indexed.as_deref() == Some(m) && (ann == Ann::Approximate || filter.is_none());
    let text = if through_index {
        let k = req.k;
        // The query vector as a column of a one-row table, one statement
        // (no DECLARE: a read the read-only guard and a wrapping query take).
        let vector = format!("FROM (SELECT CAST(N'{literal}' AS {ty}) AS q) AS qv\nCROSS APPLY ");
        let search = format!(
            "VECTOR_SEARCH(TABLE = {table} AS t, COLUMN = {col}, SIMILAR_TO = qv.q, METRIC = '{name}'"
        );
        match ann {
            Ann::TopN => {
                let mut text =
                    format!("SELECT TOP ({k}) t.*, s.{score}\n{vector}{search}, TOP_N = {k}) AS s");
                // Of the `k` found, those close enough (what the exact
                // search keeps too).
                if let Some(t) = req.threshold {
                    text.push_str(&format!("\nWHERE s.{score} <= {t}"));
                }
                text.push_str(&format!("\nORDER BY s.{score}"));
                text
            }
            // `WITH APPROXIMATE` takes no APPLY in its own FROM: the search
            // goes in one, as Microsoft's documentation writes it, and a
            // condition on the distance around it.
            Ann::Approximate => {
                let mut text = format!(
                    "SELECT nearest.*\n{vector}(\nSELECT TOP ({k}) WITH APPROXIMATE t.*, s.{score}\nFROM {search}) AS s"
                );
                if let Some(f) = &filter {
                    text.push_str(&format!("\nWHERE {f}"));
                }
                text.push_str(&format!("\nORDER BY s.{score}\n) AS nearest"));
                if let Some(t) = req.threshold {
                    text.push_str(&format!("\nWHERE nearest.{score} <= {t}"));
                }
                text.push_str(&format!("\nORDER BY nearest.{score}"));
                text
            }
        }
    } else {
        let mut text = format!(
            "SELECT TOP ({k}) t.*, d.{score}\nFROM {table} AS t\n\
             CROSS APPLY (SELECT VECTOR_DISTANCE('{name}', t.{col}, CAST(N'{literal}' AS {ty})) AS {score}) AS d",
            k = req.k
        );
        match (filter, req.threshold) {
            (Some(f), Some(t)) => text.push_str(&format!("\nWHERE ({f})\n  AND d.{score} <= {t}")),
            (Some(f), None) => text.push_str(&format!("\nWHERE {f}")),
            (None, Some(t)) => text.push_str(&format!("\nWHERE d.{score} <= {t}")),
            (None, None) => {}
        }
        text.push_str(&format!("\nORDER BY d.{score}"));
        text
    };
    Ok(VectorSearchScript {
        text,
        score_column: SCORE.into(),
        higher_is_closer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{ColumnFilter, FilterOp, SearchIndex};

    fn target() -> ObjectRef {
        ObjectRef {
            kind: "table".into(),
            schema: Some("dbo".into()),
            name: "items".into(),
        }
    }

    fn req(values: &[f64]) -> VectorSearch {
        VectorSearch {
            column: "embedding".into(),
            query: VectorQuery::Dense {
                values: values.to_vec(),
            },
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

    /// A request through a DiskANN index of `metric`, as the describe
    /// reports it.
    fn indexed(values: &[f64], metric: &str) -> VectorSearch {
        let mut r = req(values);
        r.index = Some(SearchIndex {
            name: Some("ix_items_embedding".into()),
            metric: Some(metric.into()),
            algorithm: Some("diskann".into()),
        });
        r
    }

    fn where_cat(base: &str) -> Result<String> {
        Ok(format!("{base}\nWHERE [cat] = N'b'"))
    }

    fn only_b() -> Vec<ColumnFilter> {
        vec![ColumnFilter {
            column: "cat".into(),
            op: FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }]
    }

    fn box_script(r: &VectorSearch) -> Result<VectorSearchScript> {
        script(Variant::SqlServer, &target(), r, &where_cat)
    }

    fn azure_script(r: &VectorSearch) -> Result<VectorSearchScript> {
        script(Variant::AzureSql, &target(), r, &where_cat)
    }

    #[test]
    fn the_distance_is_computed_once_and_orders_the_rows() {
        let s = box_script(&req(&[1.0, 2.5, -3.0])).unwrap();
        assert_eq!(
            s.text,
            "SELECT TOP (5) t.*, d.[distance]\nFROM [dbo].[items] AS t\n\
             CROSS APPLY (SELECT VECTOR_DISTANCE('cosine', t.[embedding], CAST(N'[1,2.5,-3]' AS vector(3))) AS [distance]) AS d\n\
             ORDER BY d.[distance]"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
    }

    #[test]
    fn each_metric_has_its_distance() {
        let mut r = req(&[1.0]);
        for (m, name) in [("cosine", "cosine"), ("l2", "euclidean"), ("ip", "dot")] {
            r.metric = Some(m.into());
            let s = box_script(&r).unwrap();
            assert!(
                s.text
                    .contains(&format!("VECTOR_DISTANCE('{name}', t.[embedding]")),
                "{m}: {}",
                s.text
            );
        }
        r.metric = Some("l1".into());
        assert!(matches!(box_script(&r), Err(Error::Unsupported(_))));
    }

    #[test]
    fn filters_and_threshold_go_in_the_where() {
        let mut r = req(&[1.0, 0.0]);
        r.filters = only_b();
        let s = box_script(&r).unwrap();
        assert!(
            s.text
                .ends_with("AS d\nWHERE [cat] = N'b'\nORDER BY d.[distance]"),
            "{}",
            s.text
        );
        r.threshold = Some(0.25);
        let s = box_script(&r).unwrap();
        assert!(
            s.text.ends_with(
                "AS d\nWHERE ([cat] = N'b')\n  AND d.[distance] <= 0.25\nORDER BY d.[distance]"
            ),
            "{}",
            s.text
        );
        r.filters.clear();
        let s = box_script(&r).unwrap();
        assert!(
            s.text
                .ends_with("AS d\nWHERE d.[distance] <= 0.25\nORDER BY d.[distance]"),
            "{}",
            s.text
        );
    }

    #[test]
    fn names_are_bracketed_and_the_schema_is_optional() {
        let mut r = indexed(&[1.0], "cosine");
        r.column = "my]vec".into();
        let t = ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "odd name".into(),
        };
        let s = script(Variant::SqlServer, &t, &r, &where_cat).unwrap();
        assert!(s.text.contains("TABLE = [odd name] AS t"), "{}", s.text);
        assert!(s.text.contains("COLUMN = [my]]vec]"), "{}", s.text);
        r.index = None;
        let s = script(Variant::SqlServer, &t, &r, &where_cat).unwrap();
        assert!(s.text.contains("FROM [odd name] AS t"), "{}", s.text);
        assert!(s.text.contains("t.[my]]vec]"), "{}", s.text);
    }

    /// SQL Server 2025's index: the query vector a one-row table's column,
    /// `TOP_N` in the call, the threshold over the `k` found; one `SELECT`.
    #[test]
    fn sql_server_2025_searches_through_its_diskann_index() {
        let mut r = indexed(&[1.0, 2.5, -3.0], "cosine");
        let s = box_script(&r).unwrap();
        assert_eq!(
            s.text,
            "SELECT TOP (5) t.*, s.[distance]\n\
             FROM (SELECT CAST(N'[1,2.5,-3]' AS vector(3)) AS q) AS qv\n\
             CROSS APPLY VECTOR_SEARCH(TABLE = [dbo].[items] AS t, COLUMN = [embedding], SIMILAR_TO = qv.q, METRIC = 'cosine', TOP_N = 5) AS s\n\
             ORDER BY s.[distance]"
        );
        assert_eq!(s.score_column, "distance");
        assert!(!s.higher_is_closer);
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        r.threshold = Some(0.25);
        r.metric = Some("cosine".into());
        assert!(
            box_script(&r)
                .unwrap()
                .text
                .ends_with("TOP_N = 5) AS s\nWHERE s.[distance] <= 0.25\nORDER BY s.[distance]"),
            "{}",
            box_script(&r).unwrap().text
        );
        // The index's metric is the search's when none is asked for.
        for (m, name) in [
            ("l2", "euclidean"),
            ("ip", "dot"),
            ("EUCLIDEAN", "euclidean"),
        ] {
            let s = box_script(&indexed(&[1.0], m)).unwrap();
            assert!(
                s.text.contains(&format!("METRIC = '{name}', TOP_N = 5")),
                "{m}: {}",
                s.text
            );
        }
        // An index whose kind wasn't read is DiskANN, SQL Server's only one.
        let mut r = indexed(&[1.0], "cosine");
        r.index.as_mut().unwrap().algorithm = None;
        assert!(box_script(&r).unwrap().text.contains("VECTOR_SEARCH("));
    }

    /// Where the index can't serve the search, the exact one: another
    /// metric (`VECTOR_SEARCH` fails, Msg 42227), an index of unknown
    /// metric or kind, or SQL Server 2025 with the grid's filters (they
    /// would filter the `k` found).
    #[test]
    fn the_exact_search_where_the_index_cant_serve_it() {
        let mut r = indexed(&[1.0], "cosine");
        r.metric = Some("l2".into());
        let s = box_script(&r).unwrap();
        assert!(s.text.contains("VECTOR_DISTANCE('euclidean'"), "{}", s.text);
        assert!(!s.text.contains("VECTOR_SEARCH"), "{}", s.text);

        let mut r = indexed(&[1.0], "cosine");
        r.index.as_mut().unwrap().metric = None;
        assert!(box_script(&r)
            .unwrap()
            .text
            .starts_with("SELECT TOP (5) t.*, d."));
        let mut r = indexed(&[1.0], "cosine");
        r.index.as_mut().unwrap().algorithm = Some("hnsw".into());
        assert!(box_script(&r)
            .unwrap()
            .text
            .starts_with("SELECT TOP (5) t.*, d."));

        let mut r = indexed(&[1.0], "cosine");
        r.filters = only_b();
        let s = box_script(&r).unwrap();
        assert!(
            s.text.starts_with("SELECT TOP (5) t.*, d.") && s.text.contains("WHERE [cat] = N'b'"),
            "{}",
            s.text
        );
    }

    /// Azure SQL's version 3 indexes: `TOP (k) WITH APPROXIMATE`, no
    /// `TOP_N`, the grid's filters applied while searching; in an APPLY of
    /// its own, the threshold around it.
    #[test]
    fn azure_sql_searches_with_approximate_and_its_filters() {
        let mut r = indexed(&[1.0, 0.0], "cosine");
        r.filters = only_b();
        let s = azure_script(&r).unwrap();
        assert_eq!(
            s.text,
            "SELECT nearest.*\n\
             FROM (SELECT CAST(N'[1,0]' AS vector(2)) AS q) AS qv\n\
             CROSS APPLY (\n\
             SELECT TOP (5) WITH APPROXIMATE t.*, s.[distance]\n\
             FROM VECTOR_SEARCH(TABLE = [dbo].[items] AS t, COLUMN = [embedding], SIMILAR_TO = qv.q, METRIC = 'cosine') AS s\n\
             WHERE [cat] = N'b'\n\
             ORDER BY s.[distance]\n\
             ) AS nearest\n\
             ORDER BY nearest.[distance]"
        );
        assert_eq!(dbine_driver::read_only::first_write(&s.text), None);
        r.threshold = Some(0.5);
        assert!(
            azure_script(&r).unwrap().text.ends_with(
                ") AS nearest\nWHERE nearest.[distance] <= 0.5\nORDER BY nearest.[distance]"
            ),
            "{}",
            azure_script(&r).unwrap().text
        );
        // Its version says so whatever the driver: Azure SQL through the
        // SQL Server driver.
        let mut r = indexed(&[1.0], "cosine");
        r.server_version = Some("Microsoft SQL Azure (RTM) - 12.0.2000.8".into());
        assert!(box_script(&r).unwrap().text.contains("WITH APPROXIMATE"));
        r.server_version =
            Some("Microsoft SQL Server 2025 (RTM-CU11) (KB5129223) - 17.0.5065.9 (X64)".into());
        assert!(box_script(&r).unwrap().text.contains("TOP_N = 5"));
        // No index: exact on Azure SQL too.
        assert!(azure_script(&req(&[1.0]))
            .unwrap()
            .text
            .contains("VECTOR_DISTANCE('cosine'"));
    }

    /// Vectors are SQL Server 2025's: an older server is refused with the
    /// release needed; an unknown version searches.
    #[test]
    fn older_servers_are_refused_with_the_release_needed() {
        let mut r = req(&[1.0]);
        for old in [
            "Microsoft SQL Server 2022 (RTM-CU15) (KB5041321) - 16.0.4145.4 (X64)",
            "Microsoft SQL Server 2019 (RTM) - 15.0.2000.5 (X64)",
            "16.0.4145.4",
        ] {
            r.server_version = Some(old.into());
            let e = box_script(&r).unwrap_err().to_string();
            assert!(
                e.contains("hace falta SQL Server 2025 o posterior"),
                "{old}: {e}"
            );
        }
        for ok in [
            "Microsoft SQL Server 2025 (RTM) - 17.0.1000.7 (X64)",
            "17.0.5065.9",
            "SQL Server",
            "",
        ] {
            r.server_version = Some(ok.into());
            box_script(&r).unwrap();
        }
    }

    #[test]
    fn only_the_engines_with_vectors_search() {
        for d in crate::drivers() {
            let id = d.info().id;
            let has = matches!(id, "sqlserver" | "azuresql");
            assert_eq!(d.vector_search_spec().is_some(), has, "{id}");
            assert_eq!(
                d.vector_search(&target(), &req(&[1.0])).is_ok(),
                has,
                "{id}"
            );
        }
        let spec = crate::drivers()[0].vector_search_spec().unwrap();
        assert_eq!(spec.metrics, ["cosine", "l2", "ip"]);
        assert!(spec.threshold && spec.filters);
        assert!(!spec.sparse && !spec.server_text && spec.fusions.is_empty());
        assert_eq!(spec.max_k, 0);
    }

    #[test]
    fn what_sql_server_lacks_is_refused() {
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Sparse {
            indices: vec![0],
            values: vec![1.0],
            dims: Some(3),
        };
        assert!(box_script(&r).is_err());
        let mut r = req(&[1.0]);
        r.keywords = Some("red shoes".into());
        assert!(box_script(&r).is_err());
        let mut r = req(&[1.0]);
        r.query = VectorQuery::Text {
            text: "shoes".into(),
        };
        assert!(box_script(&r).is_err());
        // A filter the driver can't add is said, not dropped.
        let mut r = req(&[1.0]);
        r.filters = only_b();
        let refuse = |_: &str| -> Result<String> { Err(Error::Unsupported("no".into())) };
        assert!(script(Variant::SqlServer, &target(), &r, &refuse).is_err());
    }

    /// A float16 column gets a float16 query vector, in the exact search
    /// and in the index's.
    #[test]
    fn a_float16_column_gets_a_float16_query() {
        use dbine_driver::{VectorElement as E, VectorMeta};
        let d = crate::drivers()
            .into_iter()
            .find(|d| d.info().id == "sqlserver")
            .unwrap();
        let mut r = req(&[1.0, 2.0]);
        r.column_type = Some(VectorMeta {
            dims: Some(2),
            element: E::F16,
            sparse: false,
        });
        let s = d.vector_search(&target(), &r).unwrap();
        assert!(s.text.contains("AS vector(2, float16))"), "{}", s.text);
        r.index = indexed(&[1.0, 2.0], "l2").index;
        let s = d.vector_search(&target(), &r).unwrap();
        assert!(
            s.text
                .contains("FROM (SELECT CAST(N'[1,2]' AS vector(2, float16)) AS q) AS qv\n"),
            "{}",
            s.text
        );
        r.column_type = None;
        r.index = None;
        assert!(d
            .vector_search(&target(), &r)
            .unwrap()
            .text
            .contains("AS vector(2))"));
    }
}
