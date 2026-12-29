//! SQL Server Showplan XML → [`Plan`] trees, as SSMS draws them.
//!
//! A batch's XML holds one `Stmt*` element per statement; those with a
//! `QueryPlan` become plans. Each `RelOp` is an operator; its child
//! operators are the `RelOp`s nested inside it (at any depth, but not
//! inside another `RelOp`). Actual figures come from
//! `RunTimeInformation/RunTimeCountersPerThread`, one element per thread:
//! rows are summed over threads, elapsed time is the slowest thread's, and
//! executions count how many times the operator logically ran (see
//! [`rel_op`]). Row-mode operators report their time with everything below
//! them; batch-mode ones only their own, which goes in `self_ms`.

use dbine_driver::plan::own_times_to_inclusive;
use dbine_driver::sql::{qualified_name, Quote};
use dbine_driver::{CompiledParam, Plan, PlanNode, SyncScript};
use roxmltree::{Document, Node};

/// Column name of the result set carrying a showplan.
pub const SHOWPLAN_COLUMN: &str = "Microsoft SQL Server 2005 XML Showplan";

pub fn parse_showplan(xml: &str, actual: bool) -> Result<Vec<Plan>, String> {
    let doc = Document::parse(xml).map_err(|e| e.to_string())?;
    let mut plans = Vec::new();
    for stmt in doc
        .descendants()
        .filter(|n| n.is_element() && n.tag_name().name().starts_with("Stmt"))
    {
        let Some(qp) = child(stmt, "QueryPlan") else {
            continue;
        };
        let Some(rel) = child(qp, "RelOp") else {
            continue;
        };
        let mut root = rel_op(rel, false);
        // Statement-level node, as SSMS shows it (SELECT / INSERT… with the
        // statement's cost), so the first operator isn't mistaken for it.
        let kind = stmt
            .attribute("StatementType")
            .unwrap_or("STATEMENT")
            .to_string();
        let mut top = PlanNode {
            op: kind.clone(),
            total_cost: attr_f(stmt, "StatementSubTreeCost").or(root.total_cost),
            self_cost: Some(0.0),
            est_rows: attr_f(stmt, "StatementEstRows"),
            actual_rows: root.actual_rows,
            ..Default::default()
        };
        top.warnings = plan_warnings(qp);
        top.warnings.extend(missing_indexes(qp));
        for (k, v) in [
            (
                "Nivel de optimización",
                stmt.attribute("StatementOptmLevel"),
            ),
            (
                "Motivo de fin de optimización",
                stmt.attribute("StatementOptmEarlyAbortReason"),
            ),
            ("Hash del plan", stmt.attribute("QueryPlanHash")),
            ("Grado de paralelismo", qp.attribute("DegreeOfParallelism")),
            (
                "Memoria concedida (KB)",
                child(qp, "MemoryGrantInfo").and_then(|m| m.attribute("GrantedMemory")),
            ),
            ("Tiempo de compilación (ms)", qp.attribute("CompileTime")),
            ("CPU de compilación (ms)", qp.attribute("CompileCPU")),
            (
                "Nivel de compatibilidad",
                stmt.attribute("CardinalityEstimationModelVersion"),
            ),
        ] {
            if let Some(v) = v {
                top.props.push((k.to_string(), v.to_string()));
            }
        }
        if let Some(t) = child(qp, "QueryTimeStats") {
            for (k, a) in [
                ("CPU total (ms)", "CpuTime"),
                ("Tiempo total (ms)", "ElapsedTime"),
            ] {
                if let Some(v) = t.attribute(a) {
                    top.props.push((k.to_string(), v.to_string()));
                }
            }
            top.actual_ms = attr_f(t, "ElapsedTime");
        }
        fill_self_costs(&mut root);
        top.children.push(root);
        own_times_to_inclusive(&mut top);
        plans.push(Plan {
            statement: stmt
                .attribute("StatementText")
                .unwrap_or_default()
                .trim()
                .to_string(),
            root: top,
            actual,
            raw_format: "showplan_xml".into(),
            raw: xml.to_string(),
        });
    }
    Ok(plans)
}

/// The parameters a plan was compiled with: name, type and value.
pub fn compiled_params(xml: &str) -> Vec<CompiledParam> {
    let Ok(doc) = Document::parse(xml) else {
        return vec![];
    };
    let mut out: Vec<CompiledParam> = Vec::new();
    for c in doc
        .descendants()
        .filter(|n| n.tag_name().name() == "ParameterList")
        .flat_map(|l| l.children())
    {
        let (Some(name), Some(value)) =
            (c.attribute("Column"), c.attribute("ParameterCompiledValue"))
        else {
            continue;
        };
        // Written in parentheses when it is a number: `(1)`.
        let value = value
            .strip_prefix('(')
            .and_then(|v| v.strip_suffix(')'))
            .unwrap_or(value);
        if !out.iter().any(|p| p.name == name) {
            out.push(CompiledParam {
                name: name.into(),
                data_type: c.attribute("ParameterDataType").map(Into::into),
                value: value.into(),
            });
        }
    }
    out
}

fn child<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    n.children()
        .find(|c| c.is_element() && c.tag_name().name() == name)
}

fn attr_f(n: Node, name: &str) -> Option<f64> {
    n.attribute(name).and_then(|v| v.parse().ok())
}

/// `RelOp`s directly below this one (not inside a deeper `RelOp`).
fn child_ops<'a, 'i>(rel: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    let mut out = Vec::new();
    let mut stack: Vec<Node> = rel.children().filter(|c| c.is_element()).collect();
    stack.reverse();
    while let Some(n) = stack.pop() {
        if n.tag_name().name() == "RelOp" {
            out.push(n);
            continue;
        }
        let mut kids: Vec<Node> = n.children().filter(|c| c.is_element()).collect();
        kids.reverse();
        stack.extend(kids);
    }
    out
}

/// First element named `name` below `n` that belongs to this operator, not
/// to a nested `RelOp`.
fn own_descendant<'a, 'i>(n: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    let mut stack: Vec<Node> = n.children().filter(|c| c.is_element()).collect();
    stack.reverse();
    while let Some(c) = stack.pop() {
        match c.tag_name().name() {
            "RelOp" => continue,
            t if t == name => return Some(c),
            _ => {
                let mut kids: Vec<Node> = c.children().filter(|k| k.is_element()).collect();
                kids.reverse();
                stack.extend(kids);
            }
        }
    }
    None
}

/// One operator and its subtree. `inner`: it sits on the inner side of a
/// Nested Loops (or of an Adaptive Join's nested-loops input) with no
/// exchange in between, so it runs once per outer row.
///
/// Executions: in a parallel zone every thread reports its own count. An
/// operator that is merely parallel (a scan, a hash join…) ran once on each
/// thread for each time its branch ran, and its estimated rows already
/// cover all threads, so it logically ran as many times as any one thread
/// ran it (the largest count). On a nested loops' inner side the outer rows
/// are shared out among the threads and each runs the inner side for its
/// own rows: there the logical count is the sum. A serial operator has one
/// thread, where both are the same.
fn rel_op(rel: Node, inner: bool) -> PlanNode {
    let physical = rel.attribute("PhysicalOp").unwrap_or("?").to_string();
    let logical = rel.attribute("LogicalOp").unwrap_or_default().to_string();
    let mut n = PlanNode {
        detail: if logical != physical {
            logical
        } else {
            String::new()
        },
        op: physical,
        total_cost: attr_f(rel, "EstimatedTotalSubtreeCost"),
        est_rows: attr_f(rel, "EstimateRows").or_else(|| attr_f(rel, "EstimatedRowsRead")),
        ..Default::default()
    };

    // The operator's own element (IndexScan, Hash, NestedLoops…): the first
    // element child that isn't bookkeeping.
    let body = rel.children().find(|c| {
        c.is_element()
            && !matches!(
                c.tag_name().name(),
                "OutputList"
                    | "RunTimeInformation"
                    | "Warnings"
                    | "MemoryFractions"
                    | "RunTimePartitionSummary"
                    | "InternalInfo"
            )
    });

    if let Some(body) = body {
        if let Some(obj) = own_descendant(body, "Object") {
            let parts: Vec<String> = ["Schema", "Table", "Index"]
                .iter()
                .filter_map(|a| obj.attribute(*a))
                .map(|v| object_part(unbracket(v)))
                .collect();
            if !parts.is_empty() {
                let mut name = parts.join(".");
                // A table-valued function reads no table: `dbo.fn()`.
                if body.tag_name().name() == "TableValuedFunction" {
                    name.push_str("()");
                }
                n.object = Some(name);
            }
        }
        for (label, tag) in [
            ("Predicado de búsqueda", "SeekPredicates"),
            ("Predicado", "Predicate"),
            ("Residual", "ProbeResidual"),
            ("Claves hash", "HashKeysProbe"),
        ] {
            if let Some(p) = body
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == tag)
            {
                let text: Vec<&str> = p
                    .descendants()
                    .filter_map(|d| d.attribute("ScalarString"))
                    .take(1)
                    .collect();
                let cols = || -> String {
                    p.descendants()
                        .filter(|d| d.tag_name().name() == "ColumnReference")
                        .filter_map(|d| d.attribute("Column"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let v = text.first().map(|s| s.to_string()).unwrap_or_else(cols);
                if !v.is_empty() {
                    n.props.push((label.to_string(), v));
                }
            }
        }
        for a in [
            "Ordered",
            "ScanDirection",
            "ForcedIndex",
            "Optimized",
            "WithUnorderedPrefetch",
            "Lookup",
        ] {
            if let Some(v) = body.attribute(a) {
                n.props.push((a.to_string(), v.to_string()));
            }
        }
        if body.attribute("Lookup") == Some("true") {
            n.detail = "Key Lookup".into();
        }
    }

    if let Some(outputs) = child(rel, "OutputList") {
        let cols: Vec<&str> = outputs
            .children()
            .filter_map(|c| c.attribute("Column"))
            .collect();
        if !cols.is_empty() {
            n.props.push(("Columnas de salida".into(), cols.join(", ")));
        }
    }

    // Actual figures: rows and reads summed over threads, elapsed time the
    // slowest thread's, executions as this function's doc says.
    let mut actual_mode = None;
    if let Some(rt) = child(rel, "RunTimeInformation") {
        let (mut rows, mut all_execs, mut most_execs, mut ms, mut reads) =
            (0.0, 0.0, 0.0_f64, None::<f64>, 0.0);
        for t in rt
            .children()
            .filter(|c| c.tag_name().name() == "RunTimeCountersPerThread")
        {
            rows += attr_f(t, "ActualRows").unwrap_or(0.0);
            let e = attr_f(t, "ActualExecutions").unwrap_or(0.0);
            all_execs += e;
            most_execs = most_execs.max(e);
            reads += attr_f(t, "ActualLogicalReads").unwrap_or(0.0);
            if let Some(e) = attr_f(t, "ActualElapsedms") {
                ms = Some(ms.map_or(e, |m: f64| m.max(e)));
            }
            actual_mode = actual_mode.or(t.attribute("ActualExecutionMode"));
        }
        let execs = if inner { all_execs } else { most_execs };
        n.actual_rows = Some(rows);
        n.executions = Some(execs);
        // A batch-mode operator times itself alone; `parse_showplan` adds
        // what's below it.
        if actual_mode.or(rel.attribute("EstimatedExecutionMode")) == Some("Batch") {
            n.self_ms = ms;
        } else {
            n.actual_ms = ms;
        }
        if reads > 0.0 {
            n.props.push(("Lecturas lógicas".into(), reads.to_string()));
        }
        if let Some(est) = n.est_rows {
            let est_total = est * execs.max(1.0);
            if rows > 0.0 && est_total > 0.0 && (rows / est_total > 10.0 || est_total / rows > 10.0)
            {
                n.warnings.push(format!(
                    "Estimación desviada: {est_total:.0} estimadas vs {rows:.0} reales"
                ));
            }
        }
    }

    for (k, a) in [
        ("Costo de E/S estimado", "EstimateIO"),
        ("Costo de CPU estimado", "EstimateCPU"),
        ("Tamaño promedio de fila (B)", "AvgRowSize"),
        ("Rebinds estimados", "EstimateRebinds"),
        ("Rewinds estimados", "EstimateRewinds"),
        ("Filas leídas estimadas", "EstimatedRowsRead"),
        ("Modo de ejecución", "EstimatedExecutionMode"),
        ("Paralelo", "Parallel"),
        ("Id de nodo", "NodeId"),
    ] {
        // The mode it ran in, when the plan is an actual one.
        let v = match a {
            "EstimatedExecutionMode" => actual_mode.or(rel.attribute(a)),
            _ => rel.attribute(a),
        };
        if let Some(v) = v {
            n.props.push((k.to_string(), v.to_string()));
        }
    }

    if let Some(w) = child(rel, "Warnings") {
        n.warnings.extend(warning_texts(w));
    }

    // Which inputs run once per outer row: a Nested Loops' second one, an
    // Adaptive Join's third (its nested-loops side). Below an exchange the
    // threads are a new set, so the count starts over.
    let per_row_from = match n.op.as_str() {
        "Nested Loops" => 1,
        "Adaptive Join" => 2,
        _ => usize::MAX,
    };
    let exchange = n.op == "Parallelism";
    n.children = child_ops(rel)
        .into_iter()
        .enumerate()
        .map(|(i, c)| rel_op(c, !exchange && (inner || i >= per_row_from)))
        .collect();
    n
}

/// A name from the showplan (`[t]`, quoted) as written: `t`.
fn unbracket(v: &str) -> String {
    match v.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
        Some(inner) => inner.replace("]]", "]"),
        None => v.to_string(),
    }
}

/// One part of [`PlanNode::object`]: plain when it's a regular identifier,
/// bracketed otherwise, so `dbo.[my table].ix` still splits into its parts
/// ([`split_name`]).
fn object_part(name: String) -> String {
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | '#' | '$'));
    if plain {
        name
    } else {
        format!("[{}]", name.replace(']', "]]"))
    }
}

/// `dbo.[my table].ix` → `dbo`, `my table`, `ix`: dots outside brackets
/// separate the parts and `]]` inside them is a `]`.
fn split_name(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut chars = s.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' => {
                while let Some(c) = chars.next() {
                    match c {
                        ']' if chars.peek() == Some(&']') => {
                            chars.next();
                            cur.push(']');
                        }
                        ']' => break,
                        c => cur.push(c),
                    }
                }
            }
            '.' => parts.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

/// `UPDATE STATISTICS [schema].[table];` for the tables behind the plan's
/// objects (`schema.table.index`, `schema.table`, `table`, as [`rel_op`]
/// names them): index names dropped, each table once. Skipped, as they have
/// no statistics to refresh from another session: temporary tables (`#t`),
/// table variables (`@t`), table-valued functions (`fn()`) and the system
/// tables under `sys` and `INFORMATION_SCHEMA`.
pub fn refresh_statistics_script(objects: &[String]) -> SyncScript {
    let mut statements: Vec<String> = Vec::new();
    for o in objects {
        if o.ends_with("()") {
            continue;
        }
        let parts = split_name(o);
        let (schema, table) = match parts.as_slice() {
            [s, t, _] | [s, t] => (Some(s.as_str()), t.as_str()),
            [t] => (None, t.as_str()),
            _ => continue,
        };
        let system = schema.is_some_and(|s| {
            s.starts_with('@')
                || s.eq_ignore_ascii_case("sys")
                || s.eq_ignore_ascii_case("INFORMATION_SCHEMA")
        });
        if table.is_empty() || table.starts_with(['#', '@']) || system {
            continue;
        }
        let sql = format!(
            "UPDATE STATISTICS {};",
            qualified_name(Quote::Bracket, schema, table)
        );
        if !statements.contains(&sql) {
            statements.push(sql);
        }
    }
    SyncScript {
        statements,
        warnings: Vec::new(),
    }
}

/// SSMS's per-operator cost: its subtree cost minus its children's.
fn fill_self_costs(n: &mut PlanNode) {
    for c in &mut n.children {
        fill_self_costs(c);
    }
    if let Some(total) = n.total_cost {
        let below: f64 = n.children.iter().filter_map(|c| c.total_cost).sum();
        n.self_cost = Some((total - below).max(0.0));
    }
}

fn plan_warnings(qp: Node) -> Vec<String> {
    child(qp, "Warnings").map(warning_texts).unwrap_or_default()
}

fn warning_texts(w: Node) -> Vec<String> {
    let mut out = Vec::new();
    for c in w.children().filter(|c| c.is_element()) {
        let text = match c.tag_name().name() {
            "PlanAffectingConvert" => format!(
                "Conversión implícita que afecta el plan: {}",
                c.attribute("Expression").unwrap_or_default()
            ),
            "SpillToTempDb" => "Volcado a tempdb (memoria insuficiente)".to_string(),
            "NoJoinPredicate" => "Join sin predicado (producto cartesiano)".to_string(),
            "ColumnsWithNoStatistics" => "Columnas sin estadísticas".to_string(),
            "UnmatchedIndexes" => "Índices filtrados que no se pudieron usar".to_string(),
            "MemoryGrantWarning" => format!(
                "Advertencia de memoria concedida: {}",
                c.attribute("GrantWarningKind").unwrap_or_default()
            ),
            "HashSpillDetails" | "SortSpillDetails" => "Volcado a disco en hash/sort".to_string(),
            other => other.to_string(),
        };
        out.push(text);
    }
    if matches!(w.attribute("NoJoinPredicate"), Some("true" | "1")) {
        out.push("Join sin predicado (producto cartesiano)".to_string());
    }
    out
}

/// "Índice faltante (impacto 87%): CREATE NONCLUSTERED INDEX …" per group.
fn missing_indexes(qp: Node) -> Vec<String> {
    let Some(mi) = child(qp, "MissingIndexes") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for group in mi
        .children()
        .filter(|c| c.tag_name().name() == "MissingIndexGroup")
    {
        let impact = group.attribute("Impact").unwrap_or("?");
        for idx in group
            .children()
            .filter(|c| c.tag_name().name() == "MissingIndex")
        {
            let table = format!(
                "{}.{}",
                idx.attribute("Schema").unwrap_or("[dbo]"),
                idx.attribute("Table").unwrap_or("?")
            );
            let cols = |usage: &str| -> Vec<String> {
                idx.children()
                    .filter(|g| {
                        g.tag_name().name() == "ColumnGroup" && g.attribute("Usage") == Some(usage)
                    })
                    .flat_map(|g| {
                        g.children()
                            .filter_map(|c| c.attribute("Name").map(str::to_string))
                    })
                    .collect()
            };
            let mut keys = cols("EQUALITY");
            keys.extend(cols("INEQUALITY"));
            let include = cols("INCLUDE");
            let mut sql = format!(
                "CREATE NONCLUSTERED INDEX [IX_sugerido] ON {table} ({})",
                keys.join(", ")
            );
            if !include.is_empty() {
                sql.push_str(&format!(" INCLUDE ({})", include.join(", ")));
            }
            out.push(format!("Índice faltante (impacto {impact}%): {sql}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan" Version="1.564">
<BatchSequence><Batch><Statements>
<StmtSimple StatementText="select * from t where a = 1" StatementType="SELECT" StatementSubTreeCost="0.5" StatementEstRows="10">
 <QueryPlan DegreeOfParallelism="1">
  <MissingIndexes><MissingIndexGroup Impact="87.5"><MissingIndex Database="[db]" Schema="[dbo]" Table="[t]">
   <ColumnGroup Usage="EQUALITY"><Column Name="[a]" ColumnId="2"/></ColumnGroup>
   <ColumnGroup Usage="INCLUDE"><Column Name="[b]" ColumnId="3"/></ColumnGroup>
  </MissingIndex></MissingIndexGroup></MissingIndexes>
  <RelOp NodeId="0" PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="10" EstimatedTotalSubtreeCost="0.5">
   <OutputList><ColumnReference Column="a"/></OutputList>
   <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="200" ActualExecutions="1" ActualElapsedms="3"/></RunTimeInformation>
   <NestedLoops Optimized="false">
    <RelOp NodeId="1" PhysicalOp="Index Seek" LogicalOp="Index Seek" EstimateRows="10" EstimatedTotalSubtreeCost="0.1">
     <IndexScan Ordered="true"><Object Database="[db]" Schema="[dbo]" Table="[t]" Index="[ix]"/>
      <SeekPredicates><SeekPredicateNew><SeekKeys><Prefix ScanType="EQ"><RangeColumns><ColumnReference Column="a"/></RangeColumns></Prefix></SeekKeys></SeekPredicateNew></SeekPredicates>
     </IndexScan>
    </RelOp>
    <RelOp NodeId="2" PhysicalOp="Clustered Index Seek" LogicalOp="Clustered Index Seek" EstimateRows="1" EstimatedTotalSubtreeCost="0.3">
     <Warnings><PlanAffectingConvert ConvertIssue="Seek Plan" Expression="CONVERT_IMPLICIT(int,[b],0)"/></Warnings>
     <IndexScan Lookup="true"><Object Schema="[dbo]" Table="[t]" Index="[pk]"/>
      <Predicate><ScalarOperator ScalarString="[t].[c]&gt;(5)"/></Predicate>
     </IndexScan>
    </RelOp>
   </NestedLoops>
  </RelOp>
 </QueryPlan>
</StmtSimple>
<StmtSimple StatementText="set nocount on" StatementType="SET ON/OFF"/>
</Statements></Batch></BatchSequence></ShowPlanXML>"#;

    #[test]
    fn showplan_becomes_a_tree() {
        let plans = parse_showplan(XML, true).unwrap();
        assert_eq!(plans.len(), 1, "statements without a plan are skipped");
        let p = &plans[0];
        assert_eq!(p.statement, "select * from t where a = 1");
        assert_eq!(p.root.op, "SELECT");
        let nl = &p.root.children[0];
        assert_eq!(nl.op, "Nested Loops");
        assert_eq!(nl.detail, "Inner Join");
        assert_eq!(nl.actual_rows, Some(200.0));
        assert!(
            nl.warnings.iter().any(|w| w.contains("desviada")),
            "10 estimated vs 200 actual"
        );
        assert_eq!(nl.children.len(), 2);
        assert_eq!(nl.object, None, "a join reads no table of its own");
        assert!(
            (nl.self_cost.unwrap() - 0.1).abs() < 1e-9,
            "0.5 - 0.1 - 0.3"
        );
        let seek = &nl.children[0];
        assert_eq!(seek.object.as_deref(), Some("dbo.t.ix"));
        let lookup = &nl.children[1];
        assert_eq!(lookup.detail, "Key Lookup");
        assert!(lookup.warnings[0].contains("CONVERT_IMPLICIT"));
        assert!(lookup
            .props
            .iter()
            .any(|(k, v)| k == "Predicado" && v.contains("[t].[c]")));
    }

    #[test]
    fn missing_index_is_suggested() {
        let p = &parse_showplan(XML, false).unwrap()[0];
        let w = p
            .root
            .warnings
            .iter()
            .find(|w| w.starts_with("Índice faltante"))
            .unwrap();
        assert!(w.contains("87.5%"));
        assert!(w.contains("ON [dbo].[t] ([a]) INCLUDE ([b])"), "{w}");
    }

    fn showplan(stmt: &str) -> String {
        format!(
            r#"<ShowPlanXML xmlns="http://schemas.microsoft.com/sqlserver/2004/07/showplan" Version="1.564">
<BatchSequence><Batch><Statements>{stmt}</Statements></Batch></BatchSequence></ShowPlanXML>"#
        )
    }

    /// A columnstore aggregate at DOP 2: the batch-mode operators time
    /// themselves alone, the row-mode exchange above them everything.
    const BATCH: &str = r#"<StmtSimple StatementText="select g, count(*) from f group by g" StatementType="SELECT" StatementSubTreeCost="2" StatementEstRows="4">
 <QueryPlan DegreeOfParallelism="2">
  <QueryTimeStats CpuTime="70" ElapsedTime="52"/>
  <RelOp NodeId="0" PhysicalOp="Parallelism" LogicalOp="Gather Streams" EstimateRows="4" EstimatedTotalSubtreeCost="2" EstimatedExecutionMode="Row" Parallel="true">
   <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="4" ActualExecutions="1" ActualExecutionMode="Row" ActualElapsedms="50"/></RunTimeInformation>
   <Parallelism>
    <RelOp NodeId="1" PhysicalOp="Hash Match" LogicalOp="Aggregate" EstimateRows="4" EstimatedTotalSubtreeCost="1.5" EstimatedExecutionMode="Batch" Parallel="true">
     <RunTimeInformation>
      <RunTimeCountersPerThread Thread="2" ActualRows="2" ActualExecutions="1" ActualExecutionMode="Batch" ActualElapsedms="12"/>
      <RunTimeCountersPerThread Thread="1" ActualRows="2" ActualExecutions="1" ActualExecutionMode="Batch" ActualElapsedms="15"/>
      <RunTimeCountersPerThread Thread="0" ActualRows="0" ActualExecutions="0" ActualExecutionMode="Batch" ActualElapsedms="0"/>
     </RunTimeInformation>
     <Hash>
      <RelOp NodeId="2" PhysicalOp="Columnstore Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="1000000" EstimatedTotalSubtreeCost="1" EstimatedExecutionMode="Batch" Parallel="true">
       <RunTimeInformation>
        <RunTimeCountersPerThread Thread="2" ActualRows="480000" ActualExecutions="1" ActualExecutionMode="Batch" ActualElapsedms="20"/>
        <RunTimeCountersPerThread Thread="1" ActualRows="520000" ActualExecutions="1" ActualExecutionMode="Batch" ActualElapsedms="25"/>
       </RunTimeInformation>
       <IndexScan><Object Database="[db]" Schema="[dbo]" Table="[f]" Index="[cci]"/></IndexScan>
      </RelOp>
     </Hash>
    </RelOp>
   </Parallelism>
  </RelOp>
 </QueryPlan>
</StmtSimple>"#;

    #[test]
    fn batch_mode_times_only_the_operator() {
        let p = &parse_showplan(&showplan(BATCH), true).unwrap()[0];
        assert_eq!(p.root.actual_ms, Some(52.0), "the statement's own figure");
        let gather = &p.root.children[0];
        assert_eq!((gather.self_ms, gather.actual_ms), (None, Some(50.0)));
        let hash = &gather.children[0];
        let scan = &hash.children[0];
        // Slowest thread's own time, then the subtree's.
        assert_eq!((scan.self_ms, scan.actual_ms), (Some(25.0), Some(25.0)));
        assert_eq!((hash.self_ms, hash.actual_ms), (Some(15.0), Some(40.0)));
        assert!(hash
            .props
            .iter()
            .any(|(k, v)| k == "Modo de ejecución" && v == "Batch"));
        // One scan for the whole operator, not one per thread.
        assert_eq!(scan.executions, Some(1.0));
        assert_eq!(scan.actual_rows, Some(1_000_000.0));
        assert!(scan.warnings.is_empty(), "{:?}", scan.warnings);
    }

    /// A parallel nested loops at DOP 2: the outer scan runs once on each
    /// thread, the inner seek once per outer row on whichever thread has it.
    const PARALLEL: &str = r#"<StmtSimple StatementText="select * from o join i on i.k = o.k" StatementType="SELECT" StatementSubTreeCost="3" StatementEstRows="500">
 <QueryPlan DegreeOfParallelism="2">
  <RelOp NodeId="0" PhysicalOp="Parallelism" LogicalOp="Gather Streams" EstimateRows="500" EstimatedTotalSubtreeCost="3" Parallel="true">
   <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="500" ActualExecutions="1" ActualElapsedms="40"/></RunTimeInformation>
   <Parallelism>
    <RelOp NodeId="1" PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="500" EstimatedTotalSubtreeCost="2.5" Parallel="true">
     <RunTimeInformation>
      <RunTimeCountersPerThread Thread="2" ActualRows="200" ActualExecutions="1" ActualElapsedms="30"/>
      <RunTimeCountersPerThread Thread="1" ActualRows="300" ActualExecutions="1" ActualElapsedms="35"/>
      <RunTimeCountersPerThread Thread="0" ActualRows="0" ActualExecutions="0"/>
     </RunTimeInformation>
     <NestedLoops Optimized="false">
      <RelOp NodeId="2" PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="500" EstimatedTotalSubtreeCost="0.5" Parallel="true">
       <RunTimeInformation>
        <RunTimeCountersPerThread Thread="2" ActualRows="200" ActualExecutions="1"/>
        <RunTimeCountersPerThread Thread="1" ActualRows="300" ActualExecutions="1"/>
        <RunTimeCountersPerThread Thread="0" ActualRows="0" ActualExecutions="0"/>
       </RunTimeInformation>
       <IndexScan><Object Database="[db]" Schema="[dbo]" Table="[o]" Index="[pk_o]"/></IndexScan>
      </RelOp>
      <RelOp NodeId="3" PhysicalOp="Index Seek" LogicalOp="Index Seek" EstimateRows="1" EstimatedTotalSubtreeCost="1.9" EstimateRebinds="499" Parallel="true">
       <RunTimeInformation>
        <RunTimeCountersPerThread Thread="2" ActualRows="200" ActualExecutions="200"/>
        <RunTimeCountersPerThread Thread="1" ActualRows="300" ActualExecutions="300"/>
        <RunTimeCountersPerThread Thread="0" ActualRows="0" ActualExecutions="0"/>
       </RunTimeInformation>
       <IndexScan><Object Database="[db]" Schema="[dbo]" Table="[i]" Index="[ix_k]"/></IndexScan>
      </RelOp>
     </NestedLoops>
    </RelOp>
   </Parallelism>
  </RelOp>
 </QueryPlan>
</StmtSimple>"#;

    #[test]
    fn parallel_operators_count_logical_executions() {
        let p = &parse_showplan(&showplan(PARALLEL), true).unwrap()[0];
        let gather = &p.root.children[0];
        assert_eq!(gather.executions, Some(1.0));
        let nl = &gather.children[0];
        assert_eq!(nl.executions, Some(1.0), "once, on two threads");
        assert_eq!(nl.actual_ms, Some(35.0), "row mode: the slowest thread");
        let (scan, seek) = (&nl.children[0], &nl.children[1]);
        assert_eq!(
            (scan.executions, scan.actual_rows),
            (Some(1.0), Some(500.0))
        );
        // 300 + 200 outer rows: one seek each.
        assert_eq!(
            (seek.executions, seek.actual_rows),
            (Some(500.0), Some(500.0))
        );
        assert!(seek.warnings.is_empty(), "1 per execution, as estimated");
    }

    /// A serial nested loops over a table-valued function, whose inner side
    /// is a parallel branch started again for each outer row.
    const REPEATED_BRANCH: &str = r#"<StmtSimple StatementText="q" StatementType="SELECT">
 <QueryPlan DegreeOfParallelism="2">
  <RelOp NodeId="0" PhysicalOp="Nested Loops" LogicalOp="Inner Join" EstimateRows="30" EstimatedTotalSubtreeCost="5">
   <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="30" ActualExecutions="1"/></RunTimeInformation>
   <NestedLoops Optimized="false">
    <RelOp NodeId="1" PhysicalOp="Table-valued function" LogicalOp="Table-valued function" EstimateRows="1" EstimatedTotalSubtreeCost="0.1">
     <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="3" ActualExecutions="1"/></RunTimeInformation>
     <TableValuedFunction><Object Database="[db]" Schema="[dbo]" Table="[fn_rows]"/></TableValuedFunction>
    </RelOp>
    <RelOp NodeId="2" PhysicalOp="Parallelism" LogicalOp="Gather Streams" EstimateRows="10" EstimatedTotalSubtreeCost="4" Parallel="true">
     <RunTimeInformation><RunTimeCountersPerThread Thread="0" ActualRows="30" ActualExecutions="3"/></RunTimeInformation>
     <Parallelism>
      <RelOp NodeId="3" PhysicalOp="Clustered Index Scan" LogicalOp="Clustered Index Scan" EstimateRows="10" EstimatedTotalSubtreeCost="3" Parallel="true">
       <RunTimeInformation>
        <RunTimeCountersPerThread Thread="1" ActualRows="18" ActualExecutions="3"/>
        <RunTimeCountersPerThread Thread="2" ActualRows="12" ActualExecutions="3"/>
       </RunTimeInformation>
       <IndexScan><Object Database="[db]" Schema="[my schema]" Table="[odd]]name.t]" Index="[pk]"/></IndexScan>
      </RelOp>
     </Parallelism>
    </RelOp>
   </NestedLoops>
  </RelOp>
 </QueryPlan>
</StmtSimple>"#;

    #[test]
    fn a_parallel_branch_on_the_inner_side_counts_its_starts() {
        let p = &parse_showplan(&showplan(REPEATED_BRANCH), true).unwrap()[0];
        let nl = &p.root.children[0];
        let (tvf, gather) = (&nl.children[0], &nl.children[1]);
        assert_eq!(tvf.object.as_deref(), Some("dbo.fn_rows()"));
        assert_eq!(gather.executions, Some(3.0), "once per outer row");
        let scan = &gather.children[0];
        assert_eq!(scan.executions, Some(3.0), "3 on each thread, not 6");
        assert_eq!(scan.actual_rows, Some(30.0));
        // Odd names stay readable and split back into their parts.
        assert_eq!(scan.object.as_deref(), Some("[my schema].[odd]]name.t].pk"));
        let objects: Vec<String> = [tvf, scan]
            .iter()
            .filter_map(|n| n.object.clone())
            .collect();
        assert_eq!(
            refresh_statistics_script(&objects).statements,
            ["UPDATE STATISTICS [my schema].[odd]]name.t];"]
        );
    }

    #[test]
    fn statistics_refresh_names_each_table_once() {
        let objects: Vec<String> = [
            "dbo.t.ix",
            "dbo.t",
            "dbo.t.pk",
            "sales.orders",
            "heap_only",
            "[my schema].[a b].ix",
            // Nothing to refresh from another session, or not a table.
            "dbo.#tmp.ix",
            "@tv",
            "@tv.pk",
            "sys.sysschobjs.clst",
            "INFORMATION_SCHEMA.x",
            "dbo.fn()",
            "",
        ]
        .map(String::from)
        .to_vec();
        let s = refresh_statistics_script(&objects);
        assert_eq!(
            s.statements,
            [
                "UPDATE STATISTICS [dbo].[t];",
                "UPDATE STATISTICS [sales].[orders];",
                "UPDATE STATISTICS [heap_only];",
                "UPDATE STATISTICS [my schema].[a b];",
            ]
        );
        assert!(s.warnings.is_empty());
    }
}
