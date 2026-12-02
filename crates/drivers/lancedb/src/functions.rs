//! The editor's completion (`Session::function_catalog`): the functions the
//! console's DataFusion context has, read from it (its scalar, aggregate,
//! window and table functions, with DataFusion's own documentation), and
//! LanceDB's: `distance()` and the other per-row distances, and `fts()`.

use dbine_driver::{FunctionInfo, FunctionKind};
use lancedb::datafusion::execution::context::SessionContext;

/// LanceDB's own, as the console registers them.
fn lancedb() -> Vec<FunctionInfo> {
    let f = |name: &str, kind, args: &str, returns: &str, about: &str| {
        FunctionInfo::new(name, kind)
            .args(args)
            .returns(returns)
            .description(about)
    };
    vec![
        f("distance", FunctionKind::Scalar, "(column, vector, 'metric=l2|cosine|dot|hamming, nprobes, refine_factor, ef, use_index')", "float", "LanceDB: la distancia de cada fila al vector. En ORDER BY distance(…) LIMIT k es la búsqueda vectorial de LanceDB, con su índice."),
        f("exact_distance", FunctionKind::Scalar, "(column, vector, 'metric=…')", "float", "LanceDB: la distancia exacta de cada fila al vector, sin índice."),
        f("cosine_distance", FunctionKind::Scalar, "(column, vector)", "float", "LanceDB: la distancia coseno de cada fila al vector."),
        f("inner_product", FunctionKind::Scalar, "(column, vector)", "float", "LanceDB: el producto interno de cada fila con el vector."),
        f("fts", FunctionKind::Table, "('table', '{\"match\": {\"column\": …, \"terms\": …}}')", "", "LanceDB: búsqueda de texto completo con el índice FTS de la tabla; trae _score."),
    ]
}

pub fn catalog() -> Vec<FunctionInfo> {
    let mut out = lancedb();
    let own: Vec<String> = out.iter().map(|f| f.name.clone()).collect();
    let ctx = SessionContext::new();
    let state = ctx.state();
    let doc = |d: Option<&lancedb::datafusion::logical_expr::Documentation>| {
        let Some(d) = d else {
            return (String::new(), String::new());
        };
        let args = d
            .syntax_example
            .find('(')
            .map(|i| d.syntax_example[i..].to_string())
            .unwrap_or_default();
        (args, d.description.clone())
    };
    let mut add = |name: &String, kind: FunctionKind, (args, about): (String, String)| {
        if !own.contains(name) {
            out.push(
                FunctionInfo::new(name.clone(), kind)
                    .args(args)
                    .description(about),
            );
        }
    };
    for (name, f) in state.scalar_functions() {
        add(name, FunctionKind::Scalar, doc(f.documentation()));
    }
    for (name, f) in state.aggregate_functions() {
        add(name, FunctionKind::Aggregate, doc(f.documentation()));
    }
    for (name, f) in state.window_functions() {
        add(name, FunctionKind::Window, doc(f.documentation()));
    }
    for name in state.table_functions().keys() {
        add(name, FunctionKind::Table, (String::new(), String::new()));
    }
    out.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then((a.kind as u8).cmp(&(b.kind as u8)))
    });
    out.dedup_by(|a, b| a.name == b.name && a.kind == b.kind);
    out
}
