//! LanceDB SQL's vector search form: `SELECT … FROM t [WHERE …] ORDER BY
//! distance(column, [vector] [, 'metric=cosine,nprobes=20']) LIMIT k`.
//!
//! The options are LanceDB's: `metric` (`l2`, also `euclidean`, the
//! default; `cosine`; `dot`; `hamming` for binary vectors), `nprobes`,
//! `refine_factor`, `ef`, `use_index=false` for a flat scan, and
//! `lower_bound` / `upper_bound`, the distances its `distance_range` keeps
//! (from the lower one, up to but not including the upper one).

use lancedb::datafusion::sql::sqlparser::ast::{
    Expr, FunctionArg, FunctionArgExpr, FunctionArguments, GroupByExpr, Ident, LimitClause,
    OrderByKind, SetExpr, Statement, TableFactor, UnaryOperator, Value,
};
use lancedb::datafusion::sql::sqlparser::dialect::GenericDialect;
use lancedb::datafusion::sql::sqlparser::parser::Parser;
use lancedb::DistanceType;

#[derive(Debug, Clone, PartialEq)]
pub struct Search {
    /// The table as the query names it (unquoted names in lower case, as
    /// DataFusion looks them up).
    pub table: String,
    pub column: String,
    pub vector: Vec<f64>,
    pub metric: DistanceType,
    pub nprobes: Option<usize>,
    pub refine_factor: Option<u32>,
    pub ef: Option<usize>,
    pub use_index: bool,
    /// `distance_range`'s bounds.
    pub lower_bound: Option<f32>,
    pub upper_bound: Option<f32>,
    /// The query's WHERE, applied before the search (LanceDB's prefilter).
    pub filter: Option<String>,
    pub limit: usize,
    pub offset: usize,
}

/// What the options string of `distance()` says.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub metric: DistanceType,
    pub nprobes: Option<usize>,
    pub refine_factor: Option<u32>,
    pub ef: Option<usize>,
    pub use_index: bool,
    pub lower_bound: Option<f32>,
    pub upper_bound: Option<f32>,
}

pub fn options(text: &str) -> Result<Options, String> {
    let mut o = Options {
        metric: DistanceType::L2,
        nprobes: None,
        refine_factor: None,
        ef: None,
        use_index: true,
        lower_bound: None,
        upper_bound: None,
    };
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| format!("Opción sin valor: «{part}» (clave=valor)"))?;
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        let number = |v: &str| -> Result<usize, String> {
            v.parse()
                .map_err(|_| format!("{k} tiene que ser un número entero, no «{v}»"))
        };
        let float = |v: &str| -> Result<f32, String> {
            v.parse::<f32>()
                .ok()
                .filter(|x| x.is_finite())
                .ok_or_else(|| format!("{k} tiene que ser un número, no «{v}»"))
        };
        match k.as_str() {
            "metric" | "distance_type" => {
                o.metric = match v.to_ascii_lowercase().as_str() {
                    "l2" | "euclidean" => DistanceType::L2,
                    "cosine" => DistanceType::Cosine,
                    "dot" => DistanceType::Dot,
                    "hamming" => DistanceType::Hamming,
                    other => {
                        return Err(format!(
                            "LanceDB no tiene la distancia «{other}»: l2, cosine, dot o hamming"
                        ))
                    }
                }
            }
            "nprobes" => o.nprobes = Some(number(v)?),
            "refine_factor" => o.refine_factor = Some(number(v)? as u32),
            "ef" => o.ef = Some(number(v)?),
            "lower_bound" => o.lower_bound = Some(float(v)?),
            "upper_bound" => o.upper_bound = Some(float(v)?),
            "use_index" => {
                o.use_index = match v.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => true,
                    "false" | "0" | "no" => false,
                    _ => return Err(format!("use_index es true o false, no «{v}»")),
                }
            }
            other => {
                return Err(format!(
                    "Opción desconocida «{other}»: metric, nprobes, refine_factor, ef, use_index, lower_bound o upper_bound"
                ))
            }
        }
    }
    Ok(o)
}

/// The vector search of `sql`, when it's LanceDB SQL's form of one (see
/// the module); `None` for any other query, which runs as it is.
pub fn detect(sql: &str) -> Option<Search> {
    let mut parsed = Parser::parse_sql(&GenericDialect {}, sql).ok()?;
    if parsed.len() != 1 {
        return None;
    }
    let Statement::Query(q) = parsed.remove(0) else {
        return None;
    };
    if q.with.is_some() || q.fetch.is_some() {
        return None;
    }
    let SetExpr::Select(select) = q.body.as_ref() else {
        return None;
    };
    if select.from.len() != 1
        || !select.from[0].joins.is_empty()
        || select.having.is_some()
        || select.distinct.is_some()
        || !matches!(&select.group_by, GroupByExpr::Expressions(g, _) if g.is_empty())
    {
        return None;
    }
    let TableFactor::Table { name, args, .. } = &select.from[0].relation else {
        return None;
    };
    if args.is_some() || name.0.len() != 1 {
        return None;
    }
    let table = normalized(name.0[0].as_ident()?);
    let OrderByKind::Expressions(order) = &q.order_by.as_ref()?.kind else {
        return None;
    };
    let [first] = order.as_slice() else {
        return None;
    };
    if first.options.asc == Some(false) {
        return None;
    }
    let Expr::Function(f) = &first.expr else {
        return None;
    };
    if f.name.0.len() != 1
        || !f.name.0[0]
            .as_ident()?
            .value
            .eq_ignore_ascii_case("distance")
    {
        return None;
    }
    let FunctionArguments::List(list) = &f.args else {
        return None;
    };
    let args: Vec<&Expr> = list
        .args
        .iter()
        .map(|a| match a {
            FunctionArg::Unnamed(FunctionArgExpr::Expr(e)) => Some(e),
            _ => None,
        })
        .collect::<Option<_>>()?;
    if !(2..=3).contains(&args.len()) {
        return None;
    }
    let column = match args[0] {
        Expr::Identifier(i) => normalized(i),
        Expr::CompoundIdentifier(parts) => normalized(parts.last()?),
        _ => return None,
    };
    let vector = numbers(args[1])?;
    let opts = match args.get(2) {
        Some(Expr::Value(v)) => match &v.value {
            Value::SingleQuotedString(s) => options(s).ok()?,
            _ => return None,
        },
        Some(_) => return None,
        None => options("").ok()?,
    };
    let (limit, offset) = match q.limit_clause.as_ref()? {
        LimitClause::LimitOffset {
            limit: Some(l),
            offset,
            limit_by,
        } if limit_by.is_empty() => (
            integer(l)?,
            match offset {
                Some(o) => integer(&o.value)?,
                None => 0,
            },
        ),
        LimitClause::OffsetCommaLimit { offset, limit } => (integer(limit)?, integer(offset)?),
        _ => return None,
    };
    Some(Search {
        table,
        column,
        vector,
        metric: opts.metric,
        nprobes: opts.nprobes,
        refine_factor: opts.refine_factor,
        ef: opts.ef,
        use_index: opts.use_index,
        lower_bound: opts.lower_bound,
        upper_bound: opts.upper_bound,
        filter: select.selection.as_ref().map(|e| e.to_string()),
        limit,
        offset,
    })
}

/// A name as DataFusion looks it up: as quoted, or in lower case.
fn normalized(i: &Ident) -> String {
    if i.quote_style.is_some() {
        i.value.clone()
    } else {
        i.value.to_lowercase()
    }
}

fn number(e: &Expr) -> Option<f64> {
    match e {
        Expr::Value(v) => match &v.value {
            Value::Number(n, _) => n.parse().ok(),
            _ => None,
        },
        Expr::UnaryOp {
            op: UnaryOperator::Minus,
            expr,
        } => number(expr).map(|n| -n),
        Expr::UnaryOp {
            op: UnaryOperator::Plus,
            expr,
        } => number(expr),
        _ => None,
    }
}

/// `[1, 2]` or `ARRAY[1, 2]`, numbers only.
fn numbers(e: &Expr) -> Option<Vec<f64>> {
    match e {
        Expr::Array(a) => a.elem.iter().map(number).collect(),
        _ => None,
    }
}

fn integer(e: &Expr) -> Option<usize> {
    number(e)
        .filter(|n| *n >= 0.0 && n.fract() == 0.0)
        .map(|n| n as usize)
}

// -- the search panel's query -----------------------------------------------------

/// What the vector search (docs/vectors.md) offers on LanceDB: the metrics
/// `distance()` takes (the index's should be asked for, or the search
/// scans), `upper_bound` as the threshold, and the WHERE as the filters.
/// No sparse vectors, text (LanceDB's embedding functions run in its
/// clients) or keywords (its hybrid search is the clients' too: the SQL
/// form has none).
pub fn spec() -> dbine_driver::VectorSearchSpec {
    use dbine_driver::vector::metric;
    dbine_driver::VectorSearchSpec {
        metrics: [metric::L2, metric::COSINE, metric::IP, metric::HAMMING]
            .iter()
            .map(|m| m.to_string())
            .collect(),
        threshold: true,
        filters: true,
        ..Default::default()
    }
}

/// LanceDB's name for a metric of [`spec`].
fn metric_option(m: &str) -> Option<&'static str> {
    use dbine_driver::vector::metric;
    Some(match m {
        metric::L2 => "l2",
        metric::COSINE => "cosine",
        metric::IP => "dot",
        metric::HAMMING => "hamming",
        _ => return None,
    })
}

/// The search as LanceDB SQL's form of one. `filtered` adds the grid's
/// filters to a `SELECT * FROM t` (the driver's `filtered_browse`).
/// `_distance` is lower-is-closer in every metric (squared L2, `1 -
/// cosine`, `1 - dot`, Hamming), and the threshold is `upper_bound`, which
/// keeps the distances below it.
pub fn script(
    target: &dbine_driver::ObjectRef,
    req: &dbine_driver::VectorSearch,
    filtered: &dyn Fn(&str) -> dbine_driver::Result<String>,
) -> dbine_driver::Result<dbine_driver::VectorSearchScript> {
    use dbine_driver::sql::{quote_ident, Quote};
    use dbine_driver::Error;
    req.check(&spec())?;
    let values = match &req.query {
        dbine_driver::VectorQuery::Dense { values } => values,
        _ => {
            return Err(Error::Unsupported(
                "LanceDB busca con un vector de números".into(),
            ))
        }
    };
    let base = format!("SELECT * FROM {}", quote_ident(Quote::Double, &target.name));
    let q = if req.filters.is_empty() {
        base
    } else {
        filtered(&base)?
    };
    let mut options = Vec::new();
    if let Some(m) = &req.metric {
        let o = metric_option(m)
            .ok_or_else(|| Error::Unsupported(format!("este motor no busca con la métrica {m}")))?;
        options.push(format!("metric={o}"));
    }
    if let Some(t) = req.threshold {
        options.push(format!("upper_bound={t}"));
    }
    let options = if options.is_empty() {
        String::new()
    } else {
        format!(", '{}'", options.join(","))
    };
    let vector = dbine_driver::vector::text(values.iter().copied());
    Ok(dbine_driver::VectorSearchScript {
        text: format!(
            "{q}\nORDER BY distance({}, {vector}{options})\nLIMIT {}",
            quote_ident(Quote::Double, &req.column),
            req.k
        ),
        score_column: "_distance".into(),
        higher_is_closer: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lancedb_sql_vector_search_is_recognized() {
        let s = detect(
            "SELECT id FROM documents ORDER BY distance(embedding, ARRAY[0.1, 0.2, 0.3], 'metric=cosine,nprobes=20') LIMIT 10",
        )
        .unwrap();
        assert_eq!(
            s,
            Search {
                table: "documents".into(),
                column: "embedding".into(),
                vector: vec![0.1, 0.2, 0.3],
                metric: DistanceType::Cosine,
                nprobes: Some(20),
                refine_factor: None,
                ef: None,
                use_index: true,
                lower_bound: None,
                upper_bound: None,
                filter: None,
                limit: 10,
                offset: 0,
            }
        );
        let s = detect(
            "select * from \"Docs\" where cat = 'a' and n > 1 order by distance(Vec, [1, -2]) asc limit 5 offset 2;",
        )
        .unwrap();
        assert_eq!(s.table, "Docs");
        assert_eq!(s.column, "vec");
        assert_eq!(s.vector, [1.0, -2.0]);
        assert_eq!(s.metric, DistanceType::L2);
        assert_eq!(s.filter.as_deref(), Some("cat = 'a' AND n > 1"));
        assert_eq!((s.limit, s.offset), (5, 2));
        let s = detect(
            "SELECT * FROM docs ORDER BY distance(v, [1,2], 'use_index=false, metric=dot') LIMIT 3",
        )
        .unwrap();
        assert!(!s.use_index);
        assert_eq!(s.metric, DistanceType::Dot);
        // Unquoted names are looked up in lower case.
        assert_eq!(
            detect("SELECT * FROM Docs ORDER BY distance(v, [1]) LIMIT 1")
                .unwrap()
                .table,
            "docs"
        );
    }

    #[test]
    fn anything_else_stays_a_plain_query() {
        for q in [
            "SELECT * FROM docs ORDER BY distance(v, [1,2])",
            "SELECT * FROM docs ORDER BY distance(v, [1,2]) DESC LIMIT 3",
            "SELECT * FROM docs a JOIN other b ON a.id = b.id ORDER BY distance(a.v, [1,2]) LIMIT 3",
            "SELECT n, count(*) FROM docs GROUP BY n ORDER BY distance(v, [1,2]) LIMIT 3",
            "SELECT * FROM docs ORDER BY exact_distance(v, [1,2]) LIMIT 3",
            "SELECT * FROM docs ORDER BY distance(v, w) LIMIT 3",
            "SELECT * FROM docs ORDER BY n, distance(v, [1,2]) LIMIT 3",
            "SELECT * FROM docs ORDER BY distance(v, [1,2]) LIMIT $1",
            "SELECT * FROM fts('docs', '{}') ORDER BY distance(v, [1,2]) LIMIT 3",
            "DELETE FROM docs",
            "not sql at all",
        ] {
            assert_eq!(detect(q), None, "{q}");
        }
    }

    #[test]
    fn options_are_lancedbs() {
        assert_eq!(
            options("metric=euclidean, nprobes = 4, refine_factor=2, ef=64").unwrap(),
            Options {
                metric: DistanceType::L2,
                nprobes: Some(4),
                refine_factor: Some(2),
                ef: Some(64),
                use_index: true,
                lower_bound: None,
                upper_bound: None,
            }
        );
        assert_eq!(options("").unwrap().metric, DistanceType::L2);
        assert_eq!(
            options("METRIC=Hamming").unwrap().metric,
            DistanceType::Hamming
        );
        assert!(options("metric=manhattan").is_err());
        assert!(options("nprobes=many").is_err());
        assert!(options("colour=red").is_err());
        let o = options("metric=cosine, upper_bound=0.25, lower_bound=-1").unwrap();
        assert_eq!((o.lower_bound, o.upper_bound), (Some(-1.0), Some(0.25)));
        assert!(options("upper_bound=near").is_err());
    }

    fn search_req(values: &[f64]) -> dbine_driver::VectorSearch {
        dbine_driver::VectorSearch {
            column: "vector".into(),
            query: dbine_driver::VectorQuery::Dense {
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

    fn docs() -> dbine_driver::ObjectRef {
        dbine_driver::ObjectRef {
            kind: "table".into(),
            schema: None,
            name: "Docs".into(),
        }
    }

    fn where_cat(base: &str) -> dbine_driver::Result<String> {
        Ok(format!("{base} WHERE \"cat\" = 'b'"))
    }

    #[test]
    fn the_search_panel_writes_lancedb_sqls_form() {
        let s = script(&docs(), &search_req(&[1.0, 0.5, -2.0]), &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM \"Docs\"\nORDER BY distance(\"vector\", [1,0.5,-2])\nLIMIT 5"
        );
        assert_eq!(
            (s.score_column.as_str(), s.higher_is_closer),
            ("_distance", false)
        );
        // What the console runs as LanceDB's search, with the same parts.
        let d = detect(&s.text).unwrap();
        assert_eq!((d.table.as_str(), d.column.as_str()), ("Docs", "vector"));
        assert_eq!((d.limit, d.metric), (5, DistanceType::L2));

        let mut r = search_req(&[1.0]);
        r.metric = Some("ip".into());
        r.threshold = Some(0.25);
        r.filters = vec![dbine_driver::ColumnFilter {
            column: "cat".into(),
            op: dbine_driver::FilterOp::Eq,
            values: vec![serde_json::json!("b")],
            sql: None,
        }];
        let s = script(&docs(), &r, &where_cat).unwrap();
        assert_eq!(
            s.text,
            "SELECT * FROM \"Docs\" WHERE \"cat\" = 'b'\nORDER BY distance(\"vector\", [1], 'metric=dot,upper_bound=0.25')\nLIMIT 5"
        );
        let d = detect(&s.text).unwrap();
        assert_eq!(d.metric, DistanceType::Dot);
        assert_eq!(d.upper_bound, Some(0.25));
        assert_eq!(d.filter.as_deref(), Some("\"cat\" = 'b'"));
        for (m, o) in [
            ("cosine", DistanceType::Cosine),
            ("hamming", DistanceType::Hamming),
            ("l2", DistanceType::L2),
        ] {
            let mut r = search_req(&[1.0]);
            r.metric = Some(m.into());
            assert_eq!(
                detect(&script(&docs(), &r, &where_cat).unwrap().text)
                    .unwrap()
                    .metric,
                o
            );
        }
    }

    #[test]
    fn what_the_sql_form_cant_say_is_refused() {
        let mut r = search_req(&[1.0]);
        r.keywords = Some("red".into());
        assert!(script(&docs(), &r, &where_cat).is_err());
        let mut r = search_req(&[1.0]);
        r.query = dbine_driver::VectorQuery::Text { text: "red".into() };
        assert!(script(&docs(), &r, &where_cat).is_err());
        let mut r = search_req(&[1.0]);
        r.metric = Some("l1".into());
        assert!(script(&docs(), &r, &where_cat).is_err());
    }
}
