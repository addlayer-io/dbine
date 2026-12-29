//! Each preset's costly statements against canned result sets.

use super::*;
use crate::presets::PRESETS;

struct Fake {
    answers: Vec<(&'static str, Option<Set>)>,
    seen: Vec<String>,
}

impl Fake {
    fn new(answers: Vec<(&'static str, Option<Set>)>) -> Fake {
        Fake {
            answers,
            seen: Vec::new(),
        }
    }
}

impl Source for Fake {
    fn query(&mut self, sql: &str) -> Result<Set> {
        self.seen.push(sql.to_string());
        match self.answers.iter().find(|(needle, _)| sql.contains(needle)) {
            Some((_, Some(set))) => Ok(set.clone()),
            _ => Err(Error::Query("no existe o sin permiso".into())),
        }
    }
}

fn preset(id: &str) -> &'static Preset {
    PRESETS.iter().find(|p| p.id == id).unwrap()
}

/// 2026-12-29 14:00:00 UTC.
const NOW: i64 = 1_798_552_800_000;

fn read(id: &str, src: &mut Fake, opts: &TopStatementsOptions) -> TopStatements {
    let p = preset(id);
    collect_at(p, &crate::script_dialect(p), src, opts, NOW).unwrap()
}

fn cell(col: &str, v: &str) -> Set {
    Set::new(&[col], vec![vec![Some(v)]])
}

#[test]
fn every_preset_has_a_source_or_a_reason() {
    for p in PRESETS {
        assert_ne!(
            support(p).is_some(),
            unsupported_reason(p).is_some(),
            "{}",
            p.id
        );
    }
    assert!(support(preset("db2")).unwrap().plans);
    assert!(support(preset("teradata")).unwrap().window);
    assert!(!support(preset("sybase")).unwrap().window);
    assert!(support(preset("odbc")).is_none());
}

#[test]
fn timestamps_and_the_servers_zone() {
    assert_eq!(naive_ms("2026-12-29 14:00:00"), Some(NOW));
    assert_eq!(naive_ms("2026-12-29-14.00.00.056622"), Some(NOW + 56));
    assert_eq!(naive_ms("2026-12-29 14:00:00-03:00"), Some(NOW));
    assert_eq!(naive_ms("1970-01-01"), Some(0));
    assert_eq!(naive_ms("Dec 29 2026"), None);
    assert_eq!(stamp(NOW), "2026-12-29 14:00:00");
    assert_eq!(stamp(951_782_400_000), "2000-02-29 00:00:00");
    // Three hours behind, and its clock four seconds slow.
    let c = Clock::new(Some(NOW - 3 * 3_600_000 - 4_000), NOW);
    assert_eq!((c.now, c.offset), (NOW - 4_000, -3 * 3_600_000));
    assert_eq!(c.epoch("2026-12-29 11:00:00"), Some(NOW));
    assert_eq!(c.epoch("1798552800"), Some(NOW));
    assert_eq!(c.local(NOW), "2026-12-29 11:00:00");
}

#[test]
fn db2_adds_up_the_plans_of_a_statement() {
    let cols = [
        "ID", "PLANID", "RUNS", "MS", "CPU", "LREADS", "LOCKMS", "STARTED", "DB", "TXT",
    ];
    let row = |plan, runs, ms, text| {
        vec![
            Some("-33"),
            Some(plan),
            Some(runs),
            Some(ms),
            Some("1.5"),
            Some("10"),
            Some("4"),
            Some("2026-12-29-11.00.00.000000"),
            Some("VENTAS"),
            Some(text),
        ]
    };
    let mut src = Fake::new(vec![
        (
            "CURRENT TIMESTAMP",
            Some(cell("1", "2026-12-29-11.00.00.000000")),
        ),
        (
            "MON_GET_DATABASE",
            Some(cell("1", "2026-12-29-10.00.00.000000")),
        ),
        (
            "MON_GET_PKG_CACHE_STMT",
            Some(Set::new(
                &cols,
                vec![
                    row("7", "2", "20", "SELECT a FROM t WHERE b = 'ana'"),
                    row("8", "5", "10", "SELECT a FROM t WHERE b = 'eva'"),
                ],
            )),
        ),
    ]);
    let top = read("db2", &mut src, &Default::default());
    assert_eq!(top.source, "MON_GET_PKG_CACHE_STMT");
    assert_eq!(top.counters_since, Some(NOW - 3_600_000));
    let t = &top.statements[0];
    assert_eq!((t.id.as_str(), t.runs, t.total_ms), ("-33", 7, 30.0));
    assert_eq!(t.text, "SELECT a FROM t WHERE b = ?");
    assert_eq!((t.last_run, t.logical_reads), (Some(NOW), Some(20.0)));
    assert_eq!(
        (t.waits[0].category, t.waits[0].ms),
        (WaitCategory::Lock, 8.0)
    );
    assert_eq!((t.plans.len(), t.plans[0].id.as_str()), (2, "8"));
}

#[test]
fn a_log_is_read_for_its_period_in_the_servers_zone() {
    let opts = TopStatementsOptions {
        from: Some(NOW - 3_600_000),
        to: Some(NOW),
        database: Some("o'b".into()),
        ..Default::default()
    };
    let mut src = Fake::new(vec![
        (
            "CURRENT_TIMESTAMP(0)",
            Some(cell("t", "2026-12-29 11:00:00-03:00")),
        ),
        ("MIN(", Some(cell("t", "2026-12-01 00:00:00"))),
        (
            "QryLogSqlV",
            Some(Set::new(
                &["TXT", "DB", "STARTED", "MS", "CPU"],
                vec![
                    vec![
                        Some("SEL 1"),
                        Some("v"),
                        Some("2026-12-29 10:30:00.000000"),
                        Some("5"),
                        Some("1"),
                    ],
                    vec![
                        Some("SEL 2"),
                        Some("v"),
                        Some("2026-12-29 10:40:00.000000"),
                        Some("15"),
                        None,
                    ],
                ],
            )),
        ),
    ]);
    let top = read("teradata", &mut src, &opts);
    let sql = &src.seen[1];
    assert!(
        sql.contains("q.StartTime >= TIMESTAMP '2026-12-29 10:00:00'"),
        "{sql}"
    );
    assert!(
        sql.contains("q.StartTime <= TIMESTAMP '2026-12-29 11:00:00'"),
        "{sql}"
    );
    assert!(sql.contains("q.DefaultDatabase = 'o''b'"), "{sql}");
    let t = &top.statements[0];
    assert_eq!((t.text.as_str(), t.runs, t.total_ms), ("SEL ?", 2, 20.0));
    assert_eq!(
        (t.p95_ms, t.max_ms, t.cpu_ms),
        (Some(15.0), Some(15.0), Some(1.0))
    );
    assert_eq!(t.last_run, Some(NOW - 20 * 60_000));
    assert!(top.since.is_some() && top.counters_since.is_none());
}

#[test]
fn a_refused_read_is_a_note_and_a_lost_connection_an_error() {
    for p in PRESETS.iter().filter(|p| support(p).is_some()) {
        let top = read(p.id, &mut Fake::new(vec![]), &Default::default());
        assert!(
            top.statements.is_empty() && !top.notes.is_empty(),
            "{}",
            p.id
        );
    }
    struct Gone;
    impl Source for Gone {
        fn query(&mut self, _: &str) -> Result<Set> {
            Err(Error::Connect("cortada".into()))
        }
    }
    for p in PRESETS.iter().filter(|p| support(p).is_some()) {
        let d = crate::script_dialect(p);
        assert!(
            collect_at(p, &d, &mut Gone, &Default::default(), NOW).is_err(),
            "{}",
            p.id
        );
    }
}

#[test]
fn an_empty_log_says_what_turns_it_on() {
    let mut src = Fake::new(vec![("syssqltrace", Some(Set::default()))]);
    let top = read("informix", &mut src, &Default::default());
    assert!(top.notes[0].contains("SQLTRACE"), "{:?}", top.notes);
}

#[test]
fn older_versions_are_read_with_the_columns_they_have() {
    let mut src = Fake::new(vec![
        (
            "1 = 0",
            Some(Set::new(
                &["SSQLID", "MetricsCount", "AvgElapsedTime", "AvgCPUTime"],
                vec![],
            )),
        ),
        ("show_cached_text", Some(Set::default())),
    ]);
    read("sybase", &mut src, &Default::default());
    let sql = src
        .seen
        .iter()
        .find(|s| s.contains("show_cached_text"))
        .unwrap();
    // As the server spells it: ASE's names are case-sensitive.
    assert!(
        sql.contains("AvgCPUTime * CONVERT(FLOAT, MetricsCount) AS CPU"),
        "{sql}"
    );
    assert!(sql.contains("NULL AS LREADS"), "{sql}");

    let mut src = Fake::new(vec![
        ("query_consumption", None),
        (
            "query_requests",
            Some(Set::new(
                &["TXT", "MS"],
                vec![vec![Some("SELECT 1"), Some("3")]],
            )),
        ),
    ]);
    assert_eq!(
        read("vertica", &mut src, &Default::default())
            .statements
            .len(),
        1
    );
}

#[test]
fn warehouse_histories_are_never_read_whole() {
    for (id, table) in [
        ("impala", "impala_query_log"),
        ("hive", "query_history"),
        ("cloudera", "query_history"),
    ] {
        let opts = TopStatementsOptions {
            database: Some("a\\'b".into()),
            ..Default::default()
        };
        let mut src = Fake::new(vec![(table, Some(Set::default()))]);
        read(id, &mut src, &opts);
        assert!(src.seen[0].contains("start_time_utc >= CAST('2026-12-28 14:00:00' AS TIMESTAMP)"));
        assert!(
            src.seen[0].contains(r"db_name = 'a\\\'b'"),
            "{}",
            src.seen[0]
        );
    }
}

#[test]
fn ids_from_outside_are_checked() {
    let which = |s: &str, p: Option<&str>| StatementPlanRef {
        statement: s.into(),
        database: None,
        plan: p.map(Into::into),
    };
    let sql = db2_entry_sql(&which("-33", Some("7"))).unwrap();
    assert!(sql.contains("STMTID = -33 AND PLANID = 7"));
    assert!(db2_entry_sql(&which("1 OR 1=1", None)).is_err());
    assert!(db2_entry_sql(&which("1", Some("x"))).is_err());
    let iris = plan_text_sql(preset("iris"), &which("%aB+/9=", None));
    assert!(iris.is_err());
    assert!(plan_text_sql(preset("iris"), &which("aB+/9=", None)).is_ok());
    assert!(plan_text_sql(preset("iris"), &which("a' OR '1", None)).is_err());
    assert!(plan_text_sql(preset("virtuoso"), &which("x", Some("12"))).is_err());
    assert!(plan_text_sql(preset("teradata"), &which("x", None)).is_err());
}

#[test]
fn no_text_keeps_a_value() {
    for p in PRESETS.iter().filter(|p| support(p).is_some()) {
        let d = crate::script_dialect(p);
        for sql in [
            "SELECT a FROM t WHERE b = 'ana'",
            "SELECT a FROM t -- it's the note\n WHERE b = 'ana'",
            "SELECT a FROM t /* it's */ WHERE b = 'an''a ana' AND c = 'ana'",
            "SELECT a FROM t WHERE b = \"ana\"",
            // Cut by the driver in the middle of a value.
            "SELECT a FROM t WHERE b = 'ana",
        ] {
            let set = Set::new(
                &["TXT", "RUNS", "MS"],
                vec![vec![Some(sql), Some("1"), Some("1")]],
            );
            let l = entries(p, &d, &set, Clock::new(None, NOW));
            let text = &crate::tally::top(l, &d, true, &Default::default())[0].text;
            let name = sql.contains('"') && !double_quotes_are_strings(p) && !d.backslash_escapes;
            assert_eq!(text.contains("ana"), name, "{}: {text}", p.id);
        }
    }
    let d = crate::script_dialect(preset("iris"));
    assert_eq!(
        without_strings("<plan>\n  Read T, k = 'ana'\n</plan>", &d, false),
        "<plan>\n  Read T, k = ?\n</plan>"
    );
}

#[test]
fn a_long_text_is_cut_and_the_read_is_bounded() {
    let long = format!("SELECT * FROM t WHERE a = 'secret{}'", "x".repeat(MAX_TEXT));
    for (id, table, limit, cut) in [
        (
            "monetdb",
            "querylog_calls",
            "LIMIT 10000",
            "SUBSTRING(q.query, 1, 20000)",
        ),
        (
            "virtuoso",
            "SYS_QUERY_LOG",
            "TOP 10000",
            "SUBSTRING(ql_text, 1, 20000)",
        ),
        (
            "nuodb",
            "QUERYPERFORMANCE",
            "LIMIT 2000",
            "SUBSTR(STATEMENT, 1, 20000)",
        ),
        ("maxdb", "COMMANDSTATISTICS", "LIMIT 2000", ""),
    ] {
        let set = Set::new(&["TXT", "MS"], vec![vec![Some(&long), Some("5")]]);
        let mut src = Fake::new(vec![(table, Some(set))]);
        let top = read(id, &mut src, &Default::default());
        assert_eq!(
            top.statements[0].text, "SELECT * FROM t WHERE a = ?",
            "{id}"
        );
        let sql = src.seen.iter().find(|s| s.contains("TXT")).unwrap();
        assert!(sql.contains(limit) && sql.contains(cut), "{sql}");
    }
}

#[test]
fn a_text_that_cant_be_cut_is_read_for_fewer_runs() {
    let row = vec![Some("SELECT 1"), Some("5")];
    let set = Set::new(&["TXT", "MS"], vec![row; MAX_ENTRIES]);
    let mut src = Fake::new(vec![("TOP 2000 ", Some(set))]);
    let top = read("virtuoso", &mut src, &Default::default());
    assert_eq!(top.statements[0].runs, MAX_ENTRIES as u64);
    assert!(
        top.notes.iter().any(|n| n.contains(" 2000 ")),
        "{:?}",
        top.notes
    );
}
