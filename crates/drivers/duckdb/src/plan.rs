//! DuckDB's `EXPLAIN (FORMAT JSON)` and `EXPLAIN (ANALYZE, FORMAT JSON)`
//! as [`PlanNode`] trees. DuckDB reports no costs; estimates come as
//! `Estimated Cardinality`. A measured plan (DuckDB 2.0) is a profile
//! object whose `operator` tree carries `intermediate_rows` and `timing`
//! (seconds): each operator's own time, so it goes to `self_ms` and
//! `actual_ms` adds up the subtree.

use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Plan, PlanNode, SyncScript};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StmtKind {
    /// Only reads: running it again to measure it is harmless.
    Read,
    /// Writes, but EXPLAIN can plan it without running it.
    Write,
    /// No plan (DDL, SET, COPY…).
    Other,
}

pub(crate) fn classify(stmt: &str) -> StmtKind {
    let words = words(stmt);
    match words.first().map(String::as_str) {
        Some("select" | "with" | "from" | "values" | "table" | "pivot" | "unpivot") => {
            if words
                .iter()
                .any(|w| matches!(w.as_str(), "insert" | "update" | "delete" | "merge"))
            {
                StmtKind::Write
            } else {
                StmtKind::Read
            }
        }
        Some("insert" | "update" | "delete" | "merge") => StmtKind::Write,
        _ => StmtKind::Other,
    }
}

fn words(stmt: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in stmt.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            quote = Some(c);
        }
        if c.is_alphanumeric() || c == '_' {
            cur.push(c.to_ascii_lowercase());
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The statement, cut to a line for messages.
pub(crate) fn short(stmt: &str) -> String {
    let one: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(60).collect::<String>())
    } else {
        one
    }
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n:.2}")
    }
}

fn estimate_warning(est: f64, act: f64) -> Option<String> {
    let (lo, hi) = if est < act { (est, act) } else { (act, est) };
    (hi - lo >= 100.0 && hi >= 10.0 * lo.max(1.0)).then(|| {
        format!(
            "Estimación de filas errada: {} estimadas, {} reales",
            fmt_num(est),
            fmt_num(act)
        )
    })
}

fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(items) => items.iter().map(text).collect::<Vec<_>>().join(", "),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn num(v: Option<&Value>) -> Option<f64> {
    v.and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
    })
}

/// The JSON of either form into a plan. Estimated plans are an array of
/// operators. A measured plan is a profile object: its `operator` array
/// wraps the real root in `RESULT_COLLECTOR`, `EXECUTE` and
/// `EXPLAIN_ANALYZE`, and `query.total_time` is the whole query.
pub(crate) fn duck_json(statement: &str, raw: &str, actual: bool) -> Result<Plan, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("plan JSON ilegible: {e}"))?;
    let mut root = match &v {
        Value::Array(items) => match items.as_slice() {
            [one] => node(one),
            many => PlanNode {
                op: "PLAN".into(),
                children: many.iter().map(node).collect(),
                ..Default::default()
            },
        },
        Value::Object(m) => profile(m)?,
        _ => return Err("plan JSON inesperado".into()),
    };
    dbine_driver::plan::own_times_to_inclusive(&mut root);
    Ok(Plan {
        statement: statement.into(),
        root,
        actual,
        raw_format: "json".into(),
        raw: raw.trim().into(),
    })
}

/// A measured profile. DuckDB 2.0 puts the tree under `operator`; the
/// previous shape put it under `children` with `latency` beside it.
fn profile(m: &serde_json::Map<String, Value>) -> Result<PlanNode, String> {
    let (mut top, skip) = if let Some(ops) = m.get("operator").and_then(Value::as_array) {
        (ops.first().ok_or("plan sin operadores")?, WRAPPERS)
    } else {
        (
            m.get("children")
                .and_then(Value::as_array)
                .and_then(|c| c.first())
                .ok_or("plan sin operadores")?,
            &["EXPLAIN_ANALYZE"][..],
        )
    };
    while skip.contains(
        &top.get("type")
            .or_else(|| top.get("operator_type"))
            .and_then(Value::as_str)
            .unwrap_or(""),
    ) {
        match top
            .get("children")
            .and_then(Value::as_array)
            .and_then(|c| c.first())
        {
            Some(c) => top = c,
            None => break,
        }
    }
    let mut root = node(top);
    for (k, val) in m {
        if !matches!(
            k.as_str(),
            "children" | "extra_info" | "query_name" | "operator"
        ) && !val.is_object()
        {
            root.props.push((format!("query {k}"), text(val)));
        }
    }
    let latency =
        num(m.get("latency")).or_else(|| num(m.get("query").and_then(|q| q.get("total_time"))));
    if let Some(latency) = latency {
        root.props
            .push(("Tiempo total (ms)".into(), fmt_num(latency * 1000.0)));
    }
    Ok(root)
}

const WRAPPERS: &[&str] = &["RESULT_COLLECTOR", "EXECUTE", "EXPLAIN_ANALYZE"];

/// `true` when a measured `EXPLAIN` came back as `{"result":"error"}`
/// with no operator tree.
pub(crate) fn unmeasured(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw).ok().is_some_and(|v| {
        v.get("result").and_then(Value::as_str) == Some("error") && v.get("operator").is_none()
    })
}

fn node(v: &Value) -> PlanNode {
    let extra = v.get("extra_info").cloned().unwrap_or(Value::Null);
    let e = |k: &str| extra.get(k).map(text).filter(|s| !s.is_empty());
    let op = v
        .get("name")
        .or_else(|| v.get("operator_name"))
        .or_else(|| v.get("type"))
        .map(text)
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut detail = Vec::new();
    if let Some(j) = e("Join Type") {
        detail.push(j);
    }
    if let Some(t) = e("Type").filter(|t| t != "Sequential Scan") {
        detail.push(t);
    }
    let est_rows = num(extra.get("Estimated Cardinality"));
    let actual_rows =
        num(v.get("operator_cardinality")).or_else(|| num(v.get("intermediate_rows")));
    let mut n = PlanNode {
        op,
        detail: detail.join(" · "),
        object: e("Table").or_else(|| e("Function")),
        est_rows,
        actual_rows,
        self_ms: num(v.get("operator_timing"))
            .or_else(|| num(v.get("timing")))
            .map(|s| s * 1000.0),
        ..Default::default()
    };
    if let (Some(e), Some(a)) = (est_rows, actual_rows) {
        n.warnings.extend(estimate_warning(e, a));
    }
    if let Value::Object(m) = &extra {
        n.props.extend(m.iter().map(|(k, v)| (k.clone(), text(v))));
    }
    if let Value::Object(m) = v {
        for (k, val) in m {
            if !matches!(
                k.as_str(),
                "children" | "extra_info" | "name" | "operator_name" | "type"
            ) && !val.is_object()
            {
                n.props.push((k.clone(), text(val)));
            }
        }
    }
    n.children = v
        .get("children")
        .and_then(Value::as_array)
        .map(|c| c.iter().map(node).collect())
        .unwrap_or_default();
    n
}

/// `ANALYZE` for the tables behind plan objects (the plan's "Actualizar
/// estadísticas…"). DuckDB names a scanned table `catalog.schema.table`
/// (1.1 on); an unqualified name is a table function (`RANGE`,
/// `READ_PARQUET`), which has no statistics, so it's skipped.
pub(crate) fn refresh_statistics(objects: &[String]) -> SyncScript {
    let mut statements: Vec<String> = Vec::new();
    for o in objects {
        let parts: Vec<&str> = o.trim().split('.').collect();
        let name: Vec<String> = match parts.as_slice() {
            [_] => continue,
            [schema, table] => vec![schema.to_string(), table.to_string()],
            [catalog, schema, table @ ..] => {
                vec![catalog.to_string(), schema.to_string(), table.join(".")]
            }
            [] => continue,
        };
        if name.iter().any(|p| p.is_empty()) {
            continue;
        }
        let q: Vec<String> = name.iter().map(|p| quote_ident(Quote::Double, p)).collect();
        let s = format!("ANALYZE {};", q.join("."));
        if !statements.contains(&s) {
            statements.push(s);
        }
    }
    SyncScript {
        statements,
        warnings: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESTIMATED: &str = r##"[
    {
        "name": "HASH_GROUP_BY",
        "children": [
            {
                "name": "HASH_JOIN",
                "children": [
                    {"name": "SEQ_SCAN ", "children": [], "extra_info": {"Table": "memory.main.a", "Type": "Sequential Scan",
                      "Projections": ["id", "g"], "Filters": "g<5", "Estimated Cardinality": "40000"}},
                    {"name": "SEQ_SCAN ", "children": [], "extra_info": {"Table": "memory.main.b", "Type": "Sequential Scan",
                      "Projections": "a_id", "Estimated Cardinality": "5000"}}
                ],
                "extra_info": {"Join Type": "INNER", "Conditions": "id = a_id", "Estimated Cardinality": "1290"}
            }
        ],
        "extra_info": {"Groups": "#0", "Aggregates": "count_star()"}
    }
]"##;

    #[test]
    fn estimated_tree() {
        let p = duck_json("q", ESTIMATED, false).unwrap();
        assert_eq!(p.root.op, "HASH_GROUP_BY");
        let join = &p.root.children[0];
        assert_eq!(
            (join.op.as_str(), join.detail.as_str()),
            ("HASH_JOIN", "INNER")
        );
        assert_eq!(join.est_rows, Some(1290.0));
        let a = &join.children[0];
        assert_eq!(
            (a.op.as_str(), a.object.as_deref()),
            ("SEQ_SCAN", Some("memory.main.a"))
        );
        assert!(a
            .props
            .iter()
            .any(|(k, v)| k == "Projections" && v == "id, g"));
        assert_eq!(a.actual_rows, None);
    }

    const ANALYZED: &str = r#"{
    "latency": 0.00519925, "rows_returned": 5, "extra_info": {}, "query_name": "EXPLAIN ...",
    "children": [
        {
            "operator_type": "EXPLAIN_ANALYZE", "operator_name": "EXPLAIN_ANALYZE", "operator_timing": 3.33e-7,
            "extra_info": {}, "operator_cardinality": 0,
            "children": [
                {
                    "operator_type": "HASH_JOIN", "operator_name": "HASH_JOIN", "operator_timing": 0.000999377,
                    "extra_info": {"Join Type": "INNER", "Conditions": "id = a_id", "Estimated Cardinality": "12"},
                    "operator_cardinality": 2500, "operator_rows_scanned": 0,
                    "children": [
                        {"operator_type": "TABLE_SCAN", "operator_name": "SEQ_SCAN ", "operator_timing": 0.001368875,
                         "operator_rows_scanned": 96256, "operator_cardinality": 500,
                         "extra_info": {"Table": "memory.main.a", "Type": "Sequential Scan", "Estimated Cardinality": "40000"},
                         "children": []}
                    ]
                }
            ]
        }
    ]
}"#;

    #[test]
    fn analyzed_tree() {
        let p = duck_json("q", ANALYZED, true).unwrap();
        let root = &p.root;
        assert_eq!(root.op, "HASH_JOIN");
        assert_eq!(root.actual_rows, Some(2500.0));
        // `operator_timing` is the operator's own time; `actual_ms` adds
        // the scan below it.
        assert!((root.self_ms.unwrap() - 0.999377).abs() < 1e-9);
        assert!((root.actual_ms.unwrap() - (0.999377 + 1.368875)).abs() < 1e-9);
        assert!(root.warnings.iter().any(|w| w.starts_with("Estimación")));
        assert!(root
            .props
            .iter()
            .any(|(k, v)| k == "Tiempo total (ms)" && v == "5.20"));
        let scan = &root.children[0];
        assert_eq!(scan.actual_rows, Some(500.0));
        assert!((scan.actual_ms.unwrap() - 1.368875).abs() < 1e-9);
        assert!(scan
            .props
            .iter()
            .any(|(k, v)| k == "operator_rows_scanned" && v == "96256"));
        assert!(scan.warnings.iter().any(|w| w.starts_with("Estimación")));
    }

    /// DuckDB 2.0's profile: `timing` per operator, wrappers skipped.
    #[test]
    fn own_times_add_up_the_tree() {
        let raw = r#"{"operator": [{"type": "RESULT_COLLECTOR", "timing": 0.0, "children": [
            {"type": "EXPLAIN_ANALYZE", "timing": 1.25e-7, "children": [
              {"type": "HASH_JOIN", "timing": 0.002, "intermediate_rows": 10, "extra_info": {"Estimated Cardinality": "10"}, "children": [
                {"type": "TABLE_SCAN", "timing": 0.001, "intermediate_rows": 10, "extra_info": {"Table": "memory.ventas.clientes"}, "children": []},
                {"type": "TABLE_SCAN", "timing": 0.0005, "intermediate_rows": 10, "extra_info": {"Function": "RANGE"}, "children": []}
              ]}]}]}], "query": {"total_time": 0.004}}"#;
        let p = duck_json("q", raw, true).unwrap();
        let join = &p.root;
        assert_eq!(join.op, "HASH_JOIN");
        assert!((join.self_ms.unwrap() - 2.0).abs() < 1e-9);
        assert!((join.actual_ms.unwrap() - 3.5).abs() < 1e-9);
        let range = &join.children[1];
        assert!((range.self_ms.unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(range.actual_ms, range.self_ms);
        // An estimated plan has no times.
        let e = duck_json("q", ESTIMATED, false).unwrap();
        assert_eq!((e.root.actual_ms, e.root.self_ms), (None, None));
    }

    #[test]
    fn statistics_refresh_per_table() {
        let s = refresh_statistics(&[
            "memory.ventas.clientes".into(),
            "RANGE".into(),
            "memory.ventas.clientes".into(),
            "ventas.pedidos".into(),
            "memory.main.T.x".into(),
            "a\"b.c".into(),
        ]);
        assert_eq!(
            s.statements,
            [
                r#"ANALYZE "memory"."ventas"."clientes";"#,
                r#"ANALYZE "ventas"."pedidos";"#,
                r#"ANALYZE "memory"."main"."T.x";"#,
                r#"ANALYZE "a""b"."c";"#,
            ]
        );
        assert!(s.warnings.is_empty());
        assert!(refresh_statistics(&["READ_PARQUET".into()])
            .statements
            .is_empty());
    }

    #[test]
    fn an_unmeasured_profile_is_recognized() {
        assert!(unmeasured(r#"{"result": "error"}"#));
        assert!(!unmeasured(ANALYZED));
    }

    #[test]
    fn statement_kinds() {
        assert_eq!(classify("FROM t SELECT a"), StmtKind::Read);
        assert_eq!(classify("delete from t"), StmtKind::Write);
        assert_eq!(classify("create table t as select 1"), StmtKind::Other);
    }
}
