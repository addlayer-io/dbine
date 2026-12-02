//! LanceDB's own "Chequeo de salud" findings (`Session::health_checks`),
//! from the tables' manifests: small files a compaction would merge, too
//! many fragments, deleted rows still on disk, and rows an index doesn't
//! cover yet. Each points to the `OPTIMIZE` that fixes it, one statement
//! per table, for the user to run.

use crate::facts::Facts;
use dbine_driver::health::{HealthCheck, Severity};

const STORAGE: &str = "Almacenamiento";
const INDEXES: &str = "Índices";
/// Fragments from which a table has too many, whatever their size.
pub const MANY_FRAGMENTS: u64 = 100;
/// Small fragments from which merging them is a warning, not a note.
pub const MANY_SMALL: u64 = 10;
/// The share of deleted rows that makes it a warning.
pub const DELETED_SHARE: f64 = 0.10;
/// The share of a table's rows an index may leave out before it's a
/// warning, and the count that is one anyway.
pub const UNINDEXED_SHARE: f64 = 0.10;
pub const UNINDEXED_ROWS: u64 = 100_000;

fn q(name: &str) -> String {
    dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, name)
}

fn script(tables: &[&Facts], tail: &str) -> String {
    tables
        .iter()
        .map(|f| {
            // Lance compacts the fragments an index covers apart from the
            // rest: the new rows go into the indexes first, so they all merge.
            let first = if tail == " COMPACT" && f.unindexed() > 0 {
                format!("OPTIMIZE {} INDEX;\n", q(&f.name))
            } else {
                String::new()
            };
            format!("{first}OPTIMIZE {}{tail};", q(&f.name))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One check: `hits` the tables it's about, each with its line in the
/// objects and whether it's serious.
fn check(
    id: &str,
    category: &str,
    hits: Vec<(&Facts, String, bool)>,
    found: &str,
    fine: &str,
    detail: &str,
    tail: &str,
) -> HealthCheck {
    if hits.is_empty() {
        return HealthCheck::new(id, category, fine, Severity::Ok);
    }
    let severity = if hits.iter().any(|(_, _, bad)| *bad) {
        Severity::Warning
    } else {
        Severity::Info
    };
    let tables: Vec<&Facts> = hits.iter().map(|(f, _, _)| *f).collect();
    HealthCheck::new(id, category, found, severity)
        .detail(detail)
        .objects(hits.iter().map(|(_, line, _)| line.clone()).collect())
        .fix(script(&tables, tail))
}

pub fn checks(facts: &[Facts]) -> Vec<HealthCheck> {
    let mut out = Vec::new();
    let small: Vec<(&Facts, String, bool)> = facts
        .iter()
        .filter(|f| f.small_fragments >= 2)
        .map(|f| {
            (
                f,
                format!(
                    "{} ({} de {} fragmentos chicos)",
                    f.name, f.small_fragments, f.fragments
                ),
                f.small_fragments >= MANY_SMALL,
            )
        })
        .collect();
    out.push(check(
        "small_files",
        STORAGE,
        small,
        "Tablas con archivos chicos para unir",
        "Ninguna tabla tiene archivos chicos para unir",
        "Cada escritura de LanceDB deja sus filas en archivos nuevos: muchos archivos chicos hacen más lentas las lecturas y las búsquedas. La compactación (OPTIMIZE … COMPACT) los une en menos archivos, más grandes; los índices siguen sirviendo. LanceDB no une los fragmentos que un índice cubre con los que no: antes, OPTIMIZE … INDEX suma a los índices las filas nuevas.",
        " COMPACT",
    ));
    let many: Vec<(&Facts, String, bool)> = facts
        .iter()
        .filter(|f| f.fragments >= MANY_FRAGMENTS)
        .map(|f| (f, format!("{} ({} fragmentos)", f.name, f.fragments), true))
        .collect();
    out.push(check(
        "fragments",
        STORAGE,
        many,
        "Tablas con demasiados fragmentos",
        "Ninguna tabla tiene demasiados fragmentos",
        "Una tabla con cientos de fragmentos abre un archivo por fragmento en cada consulta. La compactación (OPTIMIZE … COMPACT) los une.",
        " COMPACT",
    ));
    let deleted: Vec<(&Facts, String, bool)> = facts
        .iter()
        .filter_map(|f| {
            let d = f.deleted.filter(|d| *d > 0)?;
            let share = d as f64 / (f.rows + d) as f64;
            Some((
                f,
                format!(
                    "{} ({d} filas borradas, {:.0} % de lo que ocupa)",
                    f.name,
                    share * 100.0
                ),
                share >= DELETED_SHARE,
            ))
        })
        .collect();
    out.push(check(
        "deleted_rows",
        STORAGE,
        deleted,
        "Tablas con filas borradas que siguen en disco",
        "Ninguna tabla guarda filas borradas",
        "LanceDB marca las filas borradas sin sacarlas de sus archivos: siguen ocupando lugar y se leen para descartarlas. La compactación (OPTIMIZE … COMPACT) reescribe los archivos sin ellas.",
        " COMPACT",
    ));
    let mut unindexed: Vec<(&Facts, String, bool)> = Vec::new();
    for f in facts {
        let lines: Vec<(String, bool)> = f
            .indexes
            .iter()
            .filter_map(|i| {
                let n = i.unindexed_rows.filter(|n| *n > 0)?;
                let total = n + i.indexed_rows.unwrap_or(0);
                let bad = n >= UNINDEXED_ROWS || n as f64 >= UNINDEXED_SHARE * total as f64;
                Some((
                    format!("{}.{} ({n} de {total} filas sin indexar)", f.name, i.name),
                    bad,
                ))
            })
            .collect();
        for (line, bad) in lines {
            unindexed.push((f, line, bad));
        }
    }
    // One statement per table, not per index.
    let mut seen = std::collections::HashSet::new();
    let fix_tables: Vec<&Facts> = unindexed
        .iter()
        .filter(|(f, _, _)| seen.insert(f.name.clone()))
        .map(|(f, _, _)| *f)
        .collect();
    let mut c = check(
        "unindexed_rows",
        INDEXES,
        unindexed,
        "Índices con filas que todavía no cubren",
        "Todos los índices cubren todas las filas",
        "Las filas que se agregan después de armar un índice no entran en él: una búsqueda las recorre aparte, sin índice, y se hace más lenta a medida que crecen. OPTIMIZE … INDEX las suma a los índices sin armarlos de nuevo (… INDEX RETRAIN los arma de nuevo con todas las filas).",
        " INDEX",
    );
    if c.fix.is_some() {
        c.fix = Some(script(&fix_tables, " INDEX"));
    }
    out.push(c);
    out
}

impl crate::LanceSession {
    pub(crate) async fn health(&self) -> dbine_driver::Result<Vec<HealthCheck>> {
        let (facts, cut) = self.all_facts().await?;
        let mut out = checks(&facts);
        if cut {
            out.push(
                HealthCheck::new(
                    "tables_left_out",
                    STORAGE,
                    format!(
                        "Se revisaron las primeras {} tablas",
                        crate::facts::MAX_TABLES
                    ),
                    Severity::Info,
                )
                .detail("El namespace tiene más tablas: las demás no se revisaron."),
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::IndexInfo;

    fn facts(name: &str, rows: u64, deleted: u64, fragments: u64, small: u64) -> Facts {
        Facts {
            name: name.into(),
            rows,
            deleted: Some(deleted),
            fragments,
            small_fragments: small,
            ..Default::default()
        }
    }

    #[test]
    fn each_finding_points_to_its_optimize() {
        let mut a = facts("Docs", 100, 50, 120, 12);
        a.indexes.push(IndexInfo {
            name: "v".into(),
            indexed_rows: Some(50),
            unindexed_rows: Some(50),
            ..Default::default()
        });
        a.indexes.push(IndexInfo {
            name: "t".into(),
            indexed_rows: Some(99),
            unindexed_rows: Some(1),
            ..Default::default()
        });
        let b = facts("b", 1000, 1, 3, 2);
        let fine = facts("fine", 10, 0, 1, 1);
        let c = checks(&[a, b, fine]);
        let get = |id: &str| c.iter().find(|x| x.id == id).unwrap();
        let small = get("small_files");
        assert_eq!(small.severity, Severity::Warning);
        assert_eq!(small.objects.len(), 2);
        // Docs has rows no index covers: they go in first.
        assert_eq!(
            small.fix.as_deref(),
            Some("OPTIMIZE \"Docs\" INDEX;\nOPTIMIZE \"Docs\" COMPACT;\nOPTIMIZE \"b\" COMPACT;")
        );
        assert_eq!(get("fragments").severity, Severity::Warning);
        assert_eq!(get("fragments").objects, ["Docs (120 fragmentos)"]);
        let d = get("deleted_rows");
        assert_eq!(d.severity, Severity::Warning);
        assert_eq!(d.objects.len(), 2);
        let u = get("unindexed_rows");
        assert_eq!(u.severity, Severity::Warning);
        assert_eq!(u.objects.len(), 2);
        assert_eq!(u.fix.as_deref(), Some("OPTIMIZE \"Docs\" INDEX;"));
        // A few deleted rows of many: a note, not a warning.
        let c = checks(&[facts("b", 1000, 1, 1, 0)]);
        assert_eq!(
            c.iter().find(|x| x.id == "deleted_rows").unwrap().severity,
            Severity::Info
        );
        // Nothing to do: every check says it looked.
        let c = checks(&[facts("fine", 10, 0, 1, 1)]);
        assert_eq!(c.len(), 4);
        assert!(c
            .iter()
            .all(|x| x.severity == Severity::Ok && x.fix.is_none()));
    }
}
