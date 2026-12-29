//! "Consultas costosas" from V$SQLSTATS: totals of the statements still in
//! the shared pool, each with the plans in V$SQL_PLAN and the values they
//! were optimized for. It takes SELECT_CATALOG_ROLE.
//!
//! Never AWR or ASH (`DBA_HIST_*`, `V$ACTIVE_SESSION_HISTORY`): they need a
//! paid pack, even where the server's parameter lets them be read.
//!
//! A plan is fixed with a SQL plan baseline, which every edition has.

use crate::{plan, plan_rows, xplan};
use dbine_driver::{
    CompiledParam, Error, Result, StatementPlan, StatementPlanRef, StatementWait, TopStatement,
    TopStatements, TopStatementsOptions, TopStatementsOrder, TopStatementsSupport, UsedPlan,
    WaitCategory,
};
use oracledb::Connection;
use std::collections::{HashMap, HashSet};

pub(crate) const SUPPORT: TopStatementsSupport = TopStatementsSupport {
    window: false,
    waits: true,
    plans: true,
    force_plan: true,
};

/// Wait columns of V$SQLSTATS, in DBine's categories.
const WAITS: &[(&str, WaitCategory)] = &[
    ("user_io_wait_time", WaitCategory::Disk),
    // Row and table locks.
    ("application_wait_time", WaitCategory::Lock),
    // Latches and busy buffers.
    ("concurrency_wait_time", WaitCategory::Memory),
    // Between the nodes of a RAC.
    ("cluster_wait_time", WaitCategory::Network),
];

/// A `DATE` on the server's clock as epoch milliseconds.
fn epoch(date: &str) -> String {
    format!(
        "TO_CHAR(ROUND((CAST(SYS_EXTRACT_UTC(SYSTIMESTAMP) AS DATE) - DATE '1970-01-01' - (SYSDATE - {date})) * 86400) * 1000)"
    )
}

type Fields = HashMap<String, String>;

fn read_rows(
    c: &Connection,
    sql: &str,
    params: &[&dyn oracledb::ToDbValue],
) -> Result<Vec<Fields>> {
    Ok(plan_rows(c, sql, params)?
        .into_iter()
        .map(|r| r.into_iter().collect())
        .collect())
}

fn num(r: &Fields, name: &str) -> Option<f64> {
    r.get(name)?.trim().parse().ok()
}

/// One row per statement and plan. `:1`: the schema, when `one_schema`.
fn top_sql(opts: &TopStatementsOptions, one_schema: bool) -> String {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "SUM(elapsed_time)",
        TopStatementsOrder::Mean => "SUM(elapsed_time) / NULLIF(SUM(executions), 0)",
        TopStatementsOrder::Cpu => "SUM(cpu_time)",
        TopStatementsOrder::Reads => "SUM(buffer_gets)",
        TopStatementsOrder::Runs => "SUM(executions)",
    };
    let filter = if one_schema {
        " AND sql_id IN (SELECT sql_id FROM v$sql WHERE parsing_schema_name = :1)"
    } else {
        ""
    };
    let waits: String = WAITS
        .iter()
        .map(|(c, _)| format!(", TO_CHAR(s.{c}) AS {c}"))
        .collect();
    format!(
        "SELECT s.sql_id, TO_CHAR(s.plan_hash_value) AS plan_hash, TO_CHAR(s.executions) AS runs,
                TO_CHAR(s.elapsed_time) AS elapsed, TO_CHAR(s.cpu_time) AS cpu, TO_CHAR(s.rows_processed) AS row_count,
                TO_CHAR(s.buffer_gets) AS gets, TO_CHAR(s.disk_reads) AS disk_reads, {last} AS last_run, s.sql_text{waits}
           FROM v$sqlstats s
           JOIN (SELECT sql_id, ROWNUM AS place
                   FROM (SELECT sql_id FROM v$sqlstats WHERE executions > 0{filter}
                          GROUP BY sql_id ORDER BY {order} DESC NULLS LAST)
                  WHERE ROWNUM <= {limit}) t ON t.sql_id = s.sql_id
          WHERE s.executions > 0
          ORDER BY t.place, s.executions DESC",
        last = epoch("s.last_active_time"),
        limit = opts.limit(),
    )
}

fn add(a: &mut Option<f64>, b: Option<f64>) {
    if let Some(b) = b {
        *a = Some(a.unwrap_or(0.0) + b);
    }
}

/// Oracle's `ORA-` errors, the refused reads; a lost session goes on.
fn refused<T>(r: Result<T>) -> Result<std::result::Result<T, String>> {
    match r {
        Ok(v) => Ok(Ok(v)),
        Err(Error::Query(e)) => Ok(Err(e.to_string())),
        Err(e) => Err(e),
    }
}

pub(crate) fn read(c: &Connection, opts: &TopStatementsOptions) -> Result<TopStatements> {
    let mut out = TopStatements {
        source: "V$SQLSTATS".into(),
        support: SUPPORT,
        ..Default::default()
    };
    let schema = opts.database.clone().filter(|d| !d.is_empty());
    let sql = top_sql(opts, schema.is_some());
    let rows = match &schema {
        Some(s) => read_rows(c, &sql, &[s]),
        None => read_rows(c, &sql, &[]),
    };
    let rows = match refused(rows)? {
        Ok(rows) => rows,
        Err(e) => {
            out.notes.push(format!(
                "No se pudo leer V$SQLSTATS ({e}); hace falta el rol SELECT_CATALOG_ROLE."
            ));
            return Ok(out);
        }
    };
    let mut at: HashMap<String, usize> = HashMap::new();
    for r in &rows {
        let Some(id) = r.get("sql_id") else { continue };
        let i = *at.entry(id.clone()).or_insert_with(|| {
            out.statements.push(TopStatement {
                id: id.clone(),
                text: r.get("sql_text").cloned().unwrap_or_default(),
                ..Default::default()
            });
            out.statements.len() - 1
        });
        let t = &mut out.statements[i];
        let runs = num(r, "runs").unwrap_or(0.0).max(0.0) as u64;
        let total_ms = num(r, "elapsed").unwrap_or(0.0) / 1000.0;
        let last = num(r, "last_run").map(|n| n as i64);
        t.runs += runs;
        t.total_ms += total_ms;
        add(&mut t.cpu_ms, num(r, "cpu").map(|v| v / 1000.0));
        add(&mut t.rows, num(r, "row_count"));
        add(&mut t.logical_reads, num(r, "gets"));
        add(&mut t.physical_reads, num(r, "disk_reads"));
        t.last_run = t.last_run.max(last);
        for (column, category) in WAITS {
            let ms = num(r, column).unwrap_or(0.0) / 1000.0;
            if ms <= 0.0 {
                continue;
            }
            match t.waits.iter_mut().find(|w| w.name == *column) {
                Some(w) => w.ms += ms,
                None => t.waits.push(StatementWait {
                    category: *category,
                    name: column.to_string(),
                    ms,
                }),
            }
        }
        // 0: a PL/SQL block or DDL, which has no plan.
        if let Some(plan) = r.get("plan_hash").filter(|p| *p != "0") {
            t.plans.push(UsedPlan {
                id: plan.clone(),
                runs,
                total_ms,
                logical_reads: num(r, "gets"),
                last_used: last,
                forced: false,
            });
        }
    }
    for t in &mut out.statements {
        t.waits.sort_by(|a, b| b.ms.total_cmp(&a.ms));
    }
    cursors(c, &mut out)?;
    let start = format!(
        "SELECT {} AS up, {} AS now FROM v$instance",
        epoch("startup_time"),
        epoch("SYSDATE")
    );
    if let Ok(rows) = refused(read_rows(c, &start, &[]))? {
        let get = |n: &str| rows.first().and_then(|r| num(r, n)).map(|n| n as i64);
        out.since = get("up");
        out.counters_since = out.since;
        out.read_at = get("now");
    }
    Ok(out)
}

/// From V$SQL: each statement's schema, its whole text (V$SQLSTATS keeps
/// 1,000 characters) and which of its plans a fixed baseline holds.
fn cursors(c: &Connection, out: &mut TopStatements) -> Result<()> {
    let fixed: HashSet<String> = refused(read_rows(
        c,
        "SELECT plan_name FROM dba_sql_plan_baselines WHERE fixed = 'YES' AND enabled = 'YES'",
        &[],
    ))?
    .unwrap_or_default()
    .into_iter()
    .filter_map(|mut r| r.remove("plan_name"))
    .collect();
    let ids: Vec<String> = out
        .statements
        .iter()
        .filter(|t| sql_id(&t.id).is_ok())
        .map(|t| format!("'{}'", t.id))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let sql = format!(
        "SELECT sql_id, TO_CHAR(plan_hash_value) AS plan_hash, parsing_schema_name AS schema,
                sql_plan_baseline AS baseline, DBMS_LOB.SUBSTR(sql_fulltext, 1000, 1001) AS more
           FROM v$sql WHERE sql_id IN ({})",
        ids.join(", ")
    );
    let Ok(rows) = refused(read_rows(c, &sql, &[]))? else {
        return Ok(());
    };
    let mut at: HashMap<String, usize> = HashMap::new();
    for (i, t) in out.statements.iter().enumerate() {
        at.insert(t.id.clone(), i);
    }
    let mut longer = HashSet::new();
    for r in &rows {
        let Some(t) = r
            .get("sql_id")
            .and_then(|id| at.get(id))
            .map(|i| &mut out.statements[*i])
        else {
            continue;
        };
        if t.database.is_none() {
            t.database = r.get("schema").cloned();
        }
        if r.get("baseline").is_some_and(|b| fixed.contains(b)) {
            if let Some(p) = t
                .plans
                .iter_mut()
                .find(|p| Some(&p.id) == r.get("plan_hash"))
            {
                p.forced = true;
            }
        }
        if r.contains_key("more") && longer.insert(t.id.clone()) {
            t.text = full_text(c, &t.id)?.unwrap_or_else(|| t.text.clone());
        }
    }
    Ok(())
}

/// The statement's text by pieces that fit a VARCHAR2 in any character set.
fn full_text(c: &Connection, id: &str) -> Result<Option<String>> {
    let pieces: Vec<String> = (0..32)
        .map(|i| {
            format!(
                "DBMS_LOB.SUBSTR(sql_fulltext, 1000, {}) AS p{i}",
                i * 1000 + 1
            )
        })
        .collect();
    let sql = format!(
        "SELECT {} FROM v$sql WHERE sql_id = :1 AND ROWNUM = 1",
        pieces.join(", ")
    );
    Ok(refused(read_rows(c, &sql, &[&id.to_string()]))?
        .ok()
        .and_then(|rows| rows.into_iter().next())
        .map(|r| {
            (0..32)
                .filter_map(|i| r.get(&format!("p{i}")).cloned())
                .collect()
        }))
}

// ---------------------------------------------------------------------------
// One plan

/// Checked: thirteen characters of Oracle's base 32.
fn sql_id(id: &str) -> Result<&str> {
    let ok = id.len() == 13
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
    ok.then_some(id)
        .ok_or_else(|| Error::Query(format!("«{id}» no es un sql_id")))
}

fn gone() -> Error {
    Error::Query("el servidor ya no guarda ese plan".into())
}

fn plan_hash(which: &StatementPlanRef) -> Result<u64> {
    let id = which.plan.as_deref().ok_or_else(gone)?;
    id.parse()
        .map_err(|_| Error::Query(format!("«{id}» no es un plan_hash_value")))
}

pub(crate) fn plan(c: &Connection, which: &StatementPlanRef) -> Result<StatementPlan> {
    let id = sql_id(&which.statement)?.to_string();
    let hash = plan_hash(which)?;
    let child = read_rows(
        c,
        &format!(
            "SELECT TO_CHAR(MAX(child_number)) AS child FROM v$sql_plan WHERE sql_id = :1 AND plan_hash_value = {hash}"
        ),
        &[&id],
    )?
    .first()
    .and_then(|r| r.get("child").cloned())
    .ok_or_else(gone)?;
    let rows = plan_rows(
        c,
        &format!(
            "SELECT {} FROM v$sql_plan WHERE sql_id = :1 AND child_number = TO_NUMBER(:2) ORDER BY id",
            plan::select_list(&[])
        ),
        &[&id, &child],
    )?;
    if rows.is_empty() {
        return Err(gone());
    }
    let raw = xplan(
        c,
        "SELECT plan_table_output FROM TABLE(DBMS_XPLAN.DISPLAY_CURSOR(:1, TO_NUMBER(:2), 'TYPICAL'))",
        &[&id, &child],
    );
    let text = full_text(c, &id)?.unwrap_or_default();
    let other = read_rows(
        c,
        "SELECT DBMS_LOB.SUBSTR(other_xml, 2000, DBMS_LOB.INSTR(other_xml, '<peeked_binds')) AS binds
           FROM v$sql_plan
          WHERE sql_id = :1 AND child_number = TO_NUMBER(:2) AND DBMS_LOB.INSTR(other_xml, '<peeked_binds') > 0",
        &[&id, &child],
    )?;
    Ok(StatementPlan {
        plan: plan::tree(&text, &rows, false, &raw),
        compiled_params: other
            .first()
            .and_then(|r| r.get("binds"))
            .map(|x| peeked_binds(x))
            .unwrap_or_default(),
        estimated_now: false,
    })
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let from = tag.find(&format!(" {name}=\""))? + name.len() + 3;
    let rest = &tag[from..];
    rest.find('"').map(|to| &rest[..to])
}

/// `<bind nam=":B1" dty="2">c102</bind>`: the values in Oracle's own bytes.
fn peeked_binds(xml: &str) -> Vec<CompiledParam> {
    let xml = xml.split("</peeked_binds>").next().unwrap_or_default();
    let mut out = Vec::new();
    for part in xml.split("<bind ").skip(1) {
        let Some((tag, rest)) = part.split_once('>') else {
            continue;
        };
        let tag = format!(" {tag}");
        let Some(name) = attribute(&tag, "nam") else {
            continue;
        };
        let hex = if tag.ends_with('/') {
            ""
        } else {
            match rest.split_once("</bind>") {
                Some((v, _)) => v.trim(),
                // Cut short by the read.
                None => continue,
            }
        };
        let (data_type, value) = bind_value(attribute(&tag, "dty").unwrap_or_default(), hex);
        out.push(CompiledParam {
            name: name.to_string(),
            data_type: data_type.map(Into::into),
            value,
        });
    }
    out
}

fn bind_value(dty: &str, hex: &str) -> (Option<&'static str>, String) {
    let bytes: Option<Vec<u8>> = (hex.len().is_multiple_of(2) && hex.is_ascii())
        .then(|| {
            (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
                .collect()
        })
        .flatten();
    let kind = match dty {
        "1" => Some("VARCHAR2"),
        "96" => Some("CHAR"),
        "2" => Some("NUMBER"),
        "12" => Some("DATE"),
        "180" => Some("TIMESTAMP"),
        _ => None,
    };
    if hex.is_empty() {
        return (kind, "NULL".into());
    }
    let value = bytes.and_then(|b| match dty {
        "1" | "96" => String::from_utf8(b)
            .ok()
            .map(|s| format!("'{}'", s.replace('\'', "''"))),
        "2" => number(&b),
        "12" | "180" => date(&b),
        _ => None,
    });
    (kind, value.unwrap_or_else(|| format!("0x{hex}")))
}

/// Oracle's NUMBER: an exponent in base 100 and its digits.
fn number(b: &[u8]) -> Option<String> {
    let (&head, digits) = b.split_first()?;
    if head == 0x80 && digits.is_empty() {
        return Some("0".into());
    }
    let positive = head & 0x80 != 0;
    let (exponent, digits): (i32, Vec<u8>) = if positive {
        (
            i32::from(head) - 193,
            digits
                .iter()
                .map(|d| d.checked_sub(1))
                .collect::<Option<_>>()?,
        )
    } else {
        // A negative number ends in 102 when there's room.
        let digits = digits.strip_suffix(&[102]).unwrap_or(digits);
        (
            62 - i32::from(head),
            digits
                .iter()
                .map(|d| 101u8.checked_sub(*d))
                .collect::<Option<_>>()?,
        )
    };
    if digits.is_empty() || digits.iter().any(|d| *d > 99) {
        return None;
    }
    let mut whole = String::new();
    let mut fraction = String::new();
    for i in 0..=exponent.max(-1) {
        whole.push_str(&format!("{:02}", digits.get(i as usize).unwrap_or(&0)));
    }
    for _ in exponent + 1..0 {
        fraction.push_str("00");
    }
    for d in digits.iter().skip((exponent + 1).max(0) as usize) {
        fraction.push_str(&format!("{d:02}"));
    }
    let whole = whole.trim_start_matches('0');
    let fraction = fraction.trim_end_matches('0');
    Some(format!(
        "{}{}{}{fraction}",
        if positive { "" } else { "-" },
        if whole.is_empty() { "0" } else { whole },
        if fraction.is_empty() { "" } else { "." },
    ))
}

/// The seven bytes a DATE and a TIMESTAMP begin with.
fn date(b: &[u8]) -> Option<String> {
    let [century, year, month, day, h, m, s, ..] = *b else {
        return None;
    };
    Some(format!(
        "{:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        (i32::from(century) - 100) * 100 + i32::from(year) - 100,
        h.checked_sub(1)?,
        m.checked_sub(1)?,
        s.checked_sub(1)?,
    ))
}

// ---------------------------------------------------------------------------
// Fixing a plan

pub(crate) fn force_script(which: &StatementPlanRef, force: bool) -> Result<String> {
    let id = sql_id(&which.statement)?;
    let hash = plan_hash(which)?;
    Ok(if force {
        format!(
            "DECLARE\n  n PLS_INTEGER;\nBEGIN\n  n := DBMS_SPM.LOAD_PLANS_FROM_CURSOR_CACHE(\n    sql_id => '{id}', plan_hash_value => {hash}, fixed => 'YES');\n  IF n = 0 THEN\n    RAISE_APPLICATION_ERROR(-20000, 'The plan is no longer in the shared pool');\n  END IF;\nEND;\n/\n"
        )
    } else {
        // The baseline doesn't say its plan's hash: all the fixed ones of
        // the statement go.
        format!(
            "DECLARE\n  n PLS_INTEGER;\nBEGIN\n  FOR b IN (SELECT sql_handle, plan_name FROM dba_sql_plan_baselines\n             WHERE fixed = 'YES'\n               AND signature IN (SELECT exact_matching_signature FROM v$sqlstats WHERE sql_id = '{id}')) LOOP\n    n := DBMS_SPM.DROP_SQL_PLAN_BASELINE(sql_handle => b.sql_handle, plan_name => b.plan_name);\n  END LOOP;\nEND;\n/\n"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Bytes from Oracle's own `DUMP(n, 16)`.
    #[test]
    fn numbers_are_read_from_oracles_bytes() {
        for (bytes, n) in [
            ("80", "0"),
            ("c102", "1"),
            ("c2161d", "2128"),
            ("c202", "100"),
            ("c10233", "1.5"),
            ("c002", "0.01"),
            ("bf02", "0.0001"),
            ("3e6466", "-1"),
            ("3d64647a66", "?"),
            ("3e643366", "-1.5"),
        ] {
            let got = number(&hex(bytes));
            if n == "?" {
                assert_eq!(got, None, "{bytes}");
            } else {
                assert_eq!(got.as_deref(), Some(n), "{bytes}");
            }
        }
    }

    #[test]
    fn peeked_binds_are_named_and_typed() {
        let xml = r#"<peeked_binds><bind nam=":B1" pos="1" dty="2" mxl="22">c102</bind><bind nam=":N" pos="2" dty="1">4f27</bind><bind nam=":D" dty="12">787e0c1d0d1f01</bind><bind nam=":V" dty="2"/><bind nam=":R" dty="23">ff</bind><bind nam=":C" dty="2">c1"#;
        let p = peeked_binds(xml);
        let got: Vec<(&str, &str)> = p
            .iter()
            .map(|p| (p.name.as_str(), p.value.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                (":B1", "1"),
                (":N", "'O'''"),
                (":D", "2026-12-29 12:30:00"),
                (":V", "NULL"),
                (":R", "0xff"),
            ]
        );
        assert_eq!(p[0].data_type.as_deref(), Some("NUMBER"));
    }

    #[test]
    fn ids_from_outside_never_reach_the_sql() {
        let which = |s: &str, p: &str| StatementPlanRef {
            statement: s.into(),
            database: None,
            plan: Some(p.into()),
        };
        assert!(force_script(&which("abc123def456g", "77"), true)
            .unwrap()
            .contains("plan_hash_value => 77"));
        assert!(force_script(&which("abc'23def456g", "77"), true).is_err());
        assert!(force_script(&which("abc123def456g", "7;"), false).is_err());
    }
}
