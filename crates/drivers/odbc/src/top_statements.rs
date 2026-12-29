//! "Consultas costosas" ([`dbine_driver::Session::top_statements`]) per
//! preset, from what each engine keeps of its finished statements:
//!
//! | Engine | Source | Period | Plan |
//! |---|---|---|---|
//! | Db2 LUW | `MON_GET_PKG_CACHE_STMT` | totals | the cached section's |
//! | Sybase ASE | `master..monCachedStatement` (MDA) | totals | — |
//! | IRIS, Caché | `INFORMATION_SCHEMA.STATEMENTS` | totals | the statement's |
//! | NuoDB | `SYSTEM.QUERYPERFORMANCEMETRICS` | totals, the current hour | — |
//! | MaxDB | `SYSINFO.COMMANDSTATISTICS` | totals | — |
//! | Ignite 2 | `SYS.SQL_QUERIES_HISTORY` | totals | — |
//! | Informix, GBase 8s | `sysmaster:syssqltrace` (SQLTRACE) | yes | — |
//! | Teradata | `DBC.QryLogV` (DBQL) | yes | — |
//! | Vertica | `v_monitor.query_requests` | yes | — |
//! | Exasol | `EXA_DBA_AUDIT_SQL` (auditing) | yes | — |
//! | Netezza | `_V_QRYHIST` | yes | — |
//! | Dameng | `V$SQL_HISTORY` | yes | — |
//! | Ocient | `sys.completed_queries` | yes | — |
//! | MonetDB | `sys.querylog_calls` | yes | — |
//! | Virtuoso | `DB.DBA.SYS_QUERY_LOG` | yes | |
//! | Impala | `sys.impala_query_log` | yes | — |
//! | Hive, Cloudera | `sys.query_history` | yes | — |
//!
//! Only Db2, Virtuoso and IRIS hash a statement without its values; for the
//! rest the text without them is the group. Everything goes through
//! [`Source`], so it's tested with canned sets.

use crate::design::{eng, Eng};
use crate::monitor::{parse, Set, Source};
use crate::presets::Preset;
use crate::tally::{self, Entry};
use dbine_driver::sql::{name_tokens, ScriptDialect, TokenKind};
use dbine_driver::{
    Error, Result, StatementPlanRef, StatementWait, TopStatements, TopStatementsOptions,
    TopStatementsOrder, TopStatementsSupport, WaitCategory,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// Characters read of a statement at most.
const MAX_TEXT: usize = 20_000;
/// Cache entries read at most, the costliest first.
const MAX_ENTRIES: usize = 2_000;
/// Runs read of a log at most, the longest first.
const MAX_RUNS: usize = 10_000;
/// What a log is read for when nobody says since when.
const DAY: i64 = 86_400_000;

/// Why a preset has no costly statements, in Spanish (for the error and the
/// docs).
pub fn unsupported_reason(p: &Preset) -> Option<&'static str> {
    Some(match eng(p) {
        Eng::Db2 | Eng::Ase | Eng::Iris | Eng::NuoDb | Eng::MaxDb | Eng::Ignite | Eng::Informix
        | Eng::Teradata | Eng::Vertica | Eng::Exasol | Eng::Netezza | Eng::Dameng | Eng::Ocient
        | Eng::MonetDb | Eng::Virtuoso | Eng::Impala | Eng::Hive => return None,
        Eng::Generic | Eng::SqlServer => "el preset ODBC genérico no conoce las estadísticas del motor: usá el preset del motor",
        Eng::Db2i => "Db2 for i solo entrega su caché de planes volcándola a una tabla (QSYS2.DUMP_PLAN_CACHE), y DBine no escribe en el servidor para esto",
        Eng::Db2zos => "Db2 for z/OS solo entrega su caché de sentencias con EXPLAIN STMTCACHE, que escribe en tablas del usuario y necesita la traza IFCID 318",
        Eng::Sqla => "SQL Anywhere solo da estas estadísticas al perfilador (sp_top_k_statements, desde la versión 17)",
        Eng::Spark => "Spark Thrift Server y Kyuubi no guardan sus consultas en vistas SQL: se ven en la interfaz web de Spark",
        Eng::Altibase => "Altibase no guarda tiempos por sentencia: su caché de planes solo cuenta usos",
        Eng::Cubrid => "CUBRID guarda sus consultas lentas en archivos del broker, no en vistas SQL",
        Eng::Access | Eng::DBase => "es una base de archivos sin servidor: nadie guarda estadísticas de las consultas",
        Eng::NetSuite => "SuiteAnalytics Connect es un servicio de solo lectura de NetSuite: no informa estadísticas de las consultas",
        Eng::Ingres | Eng::Mimer | Eng::OpenEdge | Eng::Zen | Eng::Sqream | Eng::HeavyDb
        | Eng::Machbase | Eng::Ignite3 => "este motor no guarda por SQL estadísticas de las consultas ya terminadas",
    })
}

pub fn support(p: &Preset) -> Option<TopStatementsSupport> {
    if unsupported_reason(p).is_some() {
        return None;
    }
    let e = eng(p);
    Some(TopStatementsSupport {
        window: !matches!(
            e,
            Eng::Db2 | Eng::Ase | Eng::Iris | Eng::NuoDb | Eng::MaxDb | Eng::Ignite
        ),
        waits: matches!(e, Eng::Db2 | Eng::Ase | Eng::Informix),
        plans: matches!(e, Eng::Db2 | Eng::Iris),
        force_plan: false,
    })
}

// ------------------------------------------------------------------- time

/// Days since 1970-01-01 of a Gregorian date.
fn days(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// `2026-12-29 14:33:20.056…` (or with `T`, or Db2's dashes and dots) as
/// if it were UTC.
fn naive_ms(s: &str) -> Option<i64> {
    let n: Vec<&str> = s
        .trim()
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .collect();
    let at = |i: usize| n.get(i).and_then(|v| v.parse::<i64>().ok());
    let (y, m, d) = (at(0)?, at(1)?, at(2)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y < 1000 {
        return None;
    }
    // A fraction only right after a dot: what follows a sign is the zone.
    let ms = s
        .trim()
        .get(19..)
        .and_then(|r| r.strip_prefix('.'))
        .map(|f| {
            let f: String = f.chars().take_while(char::is_ascii_digit).take(3).collect();
            format!("{f:0<3}").parse().unwrap_or(0)
        })
        .unwrap_or(0);
    let (h, mi, sec) = (at(3).unwrap_or(0), at(4).unwrap_or(0), at(5).unwrap_or(0));
    Some((((days(y, m, d) * 24 + h) * 60 + mi) * 60 + sec) * 1000 + ms)
}

/// `YYYY-MM-DD HH:MM:SS`.
fn stamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (day, s) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        s / 3600,
        s / 60 % 60,
        s % 60
    )
}

/// The server's clock: most engines keep their times in its own zone, which
/// is told from how far its clock is from UTC, to the quarter of an hour.
#[derive(Debug, Clone, Copy, Default)]
struct Clock {
    now: i64,
    offset: i64,
}

impl Clock {
    fn new(server: Option<i64>, utc: i64) -> Clock {
        const QUARTER: i64 = 900_000;
        let Some(server) = server else {
            return Clock {
                now: utc,
                offset: 0,
            };
        };
        let offset = ((server - utc) as f64 / QUARTER as f64).round() as i64 * QUARTER;
        Clock {
            now: server - offset,
            offset,
        }
    }

    fn local(self, epoch: i64) -> String {
        stamp(epoch + self.offset)
    }

    /// A timestamp of the server, or epoch seconds, as epoch ms.
    fn epoch(self, s: &str) -> Option<i64> {
        match s.trim().parse::<f64>() {
            Ok(secs) => Some((secs * 1000.0) as i64),
            Err(_) => naive_ms(s).map(|ms| ms - self.offset),
        }
    }
}

fn utc_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

// ----------------------------------------------------------------- reading

/// How one engine is read. `sql` names its columns `ID`, `TXT`, `DB`,
/// `RUNS` (1 without it), `MS`, `MAXMS`, `CPU`, `NROWS`, `EXAMINED`,
/// `LREADS`, `PREADS`, `STARTED`, `PLANID`, `LOCKMS`, `DISKMS` and `LOGMS`,
/// those it has.
#[derive(Default)]
struct Log {
    source: &'static str,
    sql: String,
    /// When what's read twice fails: the same without what older versions
    /// lack.
    older: Option<String>,
    /// The rows `older` is limited to, when they aren't those of `sql`.
    older_max: Option<usize>,
    /// One timestamp: the oldest the engine keeps.
    since: Option<String>,
    /// One timestamp: when its counters started.
    counters: Option<&'static str>,
    /// A row per run.
    runs: bool,
    /// What it takes to read it.
    needs: &'static str,
    /// What to say when it's empty.
    empty: Option<&'static str>,
    /// What's always worth knowing.
    note: Option<&'static str>,
}

/// The server's current timestamp; `None` where the log is in UTC.
fn clock_sql(e: Eng) -> Option<&'static str> {
    Some(match e {
        Eng::Db2 => "SELECT CURRENT TIMESTAMP FROM SYSIBM.SYSDUMMY1",
        Eng::Ase => "SELECT CONVERT(VARCHAR(30), GETDATE(), 140)",
        Eng::Teradata => "SELECT CURRENT_TIMESTAMP(0)",
        Eng::Exasol | Eng::Netezza | Eng::Ocient | Eng::MonetDb | Eng::Ignite => {
            "SELECT CURRENT_TIMESTAMP"
        }
        Eng::Dameng => "SELECT SYSDATE",
        Eng::Virtuoso => "SELECT NOW()",
        _ => return None,
    })
}

/// A string literal; Impala and Hive read backslashes in theirs.
fn lit(e: Eng, s: &str) -> String {
    if matches!(e, Eng::Impala | Eng::Hive) {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    } else {
        format!("'{}'", s.replace('\'', "''"))
    }
}

/// The columns a view has in this version, as the server spells them.
struct Columns(Vec<String>);

impl Columns {
    fn of(src: &mut dyn Source, view: &str) -> Result<Columns> {
        src.query(&format!("SELECT * FROM {view} WHERE 1 = 0"))
            .map(|s| Columns(s.cols))
    }

    fn name(&self, want: &str) -> Option<&str> {
        self.0
            .iter()
            .map(|c| c.trim())
            .find(|c| c.eq_ignore_ascii_case(want))
    }

    /// `expr` with `{}` as the column, or NULL without it.
    fn expr(&self, want: &str, expr: &str) -> String {
        self.name(want)
            .map_or("NULL".into(), |c| expr.replace("{}", c))
    }
}

fn in_db(e: Eng, column: &str, opts: &TopStatementsOptions) -> String {
    opts.database
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(|d| format!(" AND {column} = {}", lit(e, d)))
        .unwrap_or_default()
}

fn db2(opts: &TopStatementsOptions) -> Log {
    let order = match opts.order_by {
        TopStatementsOrder::Total => "MS",
        TopStatementsOrder::Mean => {
            "SUM(CAST(COORD_STMT_EXEC_TIME AS DOUBLE)) / SUM(NUM_EXECUTIONS)"
        }
        TopStatementsOrder::Cpu => "CPU",
        TopStatementsOrder::Reads => "LREADS",
        TopStatementsOrder::Runs => "RUNS",
    };
    // A maximum above the total counts the compilation too: it isn't one.
    let sql = |id: &str, plan: &str| {
        format!(
            "WITH G AS (
  SELECT {id} AS ID, {plan} AS PLANID, MAX(EXECUTABLE_ID) AS X, SUM(NUM_EXECUTIONS) AS RUNS,
         SUM(CAST(COORD_STMT_EXEC_TIME AS DOUBLE)) AS MS,
         MAX(CASE WHEN MAX_COORD_STMT_EXEC_TIME <= COORD_STMT_EXEC_TIME THEN MAX_COORD_STMT_EXEC_TIME END) AS MAXMS,
         SUM(CAST(TOTAL_CPU_TIME AS DOUBLE)) / 1000 AS CPU,
         SUM(CAST(ROWS_RETURNED + ROWS_MODIFIED AS DOUBLE)) AS NROWS, SUM(CAST(ROWS_READ AS DOUBLE)) AS EXAMINED,
         SUM(CAST(POOL_DATA_L_READS + POOL_INDEX_L_READS + POOL_XDA_L_READS + POOL_COL_L_READS
           + POOL_TEMP_DATA_L_READS + POOL_TEMP_INDEX_L_READS + POOL_TEMP_XDA_L_READS + POOL_TEMP_COL_L_READS AS DOUBLE)) AS LREADS,
         SUM(CAST(POOL_DATA_P_READS + POOL_INDEX_P_READS + POOL_XDA_P_READS + POOL_COL_P_READS
           + POOL_TEMP_DATA_P_READS + POOL_TEMP_INDEX_P_READS + POOL_TEMP_XDA_P_READS + POOL_TEMP_COL_P_READS AS DOUBLE)) AS PREADS,
         SUM(CAST(LOCK_WAIT_TIME AS DOUBLE)) AS LOCKMS, SUM(CAST(POOL_READ_TIME + DIRECT_READ_TIME AS DOUBLE)) AS DISKMS,
         SUM(CAST(LOG_DISK_WAIT_TIME + LOG_BUFFER_WAIT_TIME AS DOUBLE)) AS LOGMS,
         MAX(LAST_METRICS_UPDATE) AS STARTED
    FROM TABLE(MON_GET_PKG_CACHE_STMT(NULL, NULL, NULL, -2))
   WHERE NUM_EXECUTIONS > 0
   GROUP BY {id}, {plan}
   ORDER BY {order} DESC
   FETCH FIRST {MAX_ENTRIES} ROWS ONLY)
SELECT G.ID, G.PLANID, G.RUNS, G.MS, G.MAXMS, G.CPU, G.NROWS, G.EXAMINED, G.LREADS, G.PREADS,
       G.LOCKMS, G.DISKMS, G.LOGMS, G.STARTED, CURRENT SERVER AS DB,
       (SELECT CAST(SUBSTR(T.STMT_TEXT, 1, {MAX_TEXT}) AS VARCHAR({MAX_TEXT}))
          FROM TABLE(MON_GET_PKG_CACHE_STMT(NULL, G.X, NULL, -2)) AS T FETCH FIRST 1 ROW ONLY) AS TXT
  FROM G"
        )
    };
    Log {
        source: "MON_GET_PKG_CACHE_STMT",
        // DDL has no plan and, in some versions, no statement id.
        sql: sql(
            "COALESCE(VARCHAR(STMTID), 'x' CONCAT HEX(EXECUTABLE_ID))",
            "COALESCE(VARCHAR(PLANID), '0')",
        ),
        // Before 11.1 there are no ids: the text without values groups.
        older: Some(
            sql("HEX(EXECUTABLE_ID)", "CAST(NULL AS VARCHAR(20))")
                .replace("G.ID,", "CAST(NULL AS VARCHAR(20)) AS ID,"),
        ),
        counters: Some("SELECT MIN(DB_CONN_TIME) FROM TABLE(MON_GET_DATABASE(-2))"),
        needs: "el permiso EXECUTE sobre MON_GET_PKG_CACHE_STMT (o la autoridad SQLADM, DBADM o DATAACCESS)",
        ..Default::default()
    }
}

fn ase(src: &mut dyn Source, opts: &TopStatementsOptions) -> Result<Log> {
    const VIEW: &str = "master..monCachedStatement";
    let c = Columns::of(src, VIEW)?;
    let n = c.expr("MetricsCount", "CONVERT(FLOAT, {})");
    let sum = |col: &str| c.expr(col, &format!("{{}} * {n}"));
    let max = c.expr("MaxElapsedTime", "{}");
    let lock = c.expr("LockWaitTime", "{}");
    Ok(Log {
        source: "monCachedStatement",
        sql: format!(
            "SELECT TOP {MAX_ENTRIES} show_cached_text(SSQLID) AS TXT, DBName AS DB, {n} AS RUNS, {ms} AS MS, {max} AS MAXMS,
       {cpu} AS CPU, {lio} AS LREADS, {pio} AS PREADS, {scan} AS EXAMINED, {lock} AS LOCKMS,
       CONVERT(VARCHAR(30), LastUsedDate, 140) AS STARTED
  FROM {VIEW} WHERE {n} > 0{db} ORDER BY {ms} DESC",
            ms = sum("AvgElapsedTime"),
            cpu = sum("AvgCpuTime"),
            lio = sum("AvgLIO"),
            pio = sum("AvgPIO"),
            scan = sum("AvgScanRows"),
            db = in_db(Eng::Ase, "DBName", opts),
        ),
        counters: Some("SELECT CONVERT(VARCHAR(30), @@boottime, 140)"),
        needs: "el rol mon_role y la configuración «enable monitoring»",
        empty: Some("La caché de sentencias no tiene estadísticas: hacen falta «statement cache size», «enable monitoring» y «enable stmt cache monitoring» (sp_configure)."),
        ..Default::default()
    })
}

fn iris(src: &mut dyn Source) -> Result<Log> {
    const VIEW: &str = "INFORMATION_SCHEMA.STATEMENTS";
    let c = Columns::of(src, VIEW)?;
    Ok(Log {
        source: VIEW,
        sql: format!(
            "SELECT TOP {MAX_ENTRIES} Hash AS ID, SUBSTRING(Statement, 1, {MAX_TEXT}) AS TXT, StatCount AS RUNS,
       StatTotal * 1000 AS MS, {rows} AS NROWS
  FROM {VIEW} WHERE StatCount > 0 ORDER BY StatTotal DESC",
            rows = c.expr("StatRowCount", "{}"),
        ),
        needs: "permiso para leer INFORMATION_SCHEMA.STATEMENTS",
        empty: Some("El índice de sentencias SQL de este namespace no tiene estadísticas todavía: el servidor las junta una vez por hora."),
        note: Some("El servidor suma estas estadísticas una vez por hora: lo último puede no estar."),
        ..Default::default()
    })
}

fn nuodb() -> Log {
    Log {
        source: "SYSTEM.QUERYPERFORMANCEMETRICS",
        sql: format!(
            "SELECT SUBSTR(STATEMENT, 1, {MAX_TEXT}) AS TXT, \"COUNT\" AS RUNS, TOTALEXECTIME / 1000.0 AS MS, MAXEXECTIME / 1000.0 AS MAXMS
  FROM SYSTEM.QUERYPERFORMANCEMETRICS ORDER BY TOTALEXECTIME DESC LIMIT {MAX_ENTRIES}"
        ),
        needs: "permiso para leer SYSTEM.QUERYPERFORMANCEMETRICS (NuoDB 4 o posterior)",
        note: Some("NuoDB vacía estas estadísticas al empezar cada hora."),
        ..Default::default()
    }
}

/// `STATEMENT` is a LONG, which no function takes: it's cut on arrival.
fn maxdb() -> Log {
    let sql = |rest: &str| {
        format!(
            "SELECT STATEMENT AS TXT, EXECUTECOUNT AS RUNS, EXECUTETIME / 1000 AS MS, MAXEXECUTETIME / 1000 AS MAXMS,
       FETCHROWCOUNT AS NROWS, READROWCOUNT AS EXAMINED, VIRTUALREADCOUNT AS LREADS, PHYSICALREADCOUNT AS PREADS
  FROM SYSINFO.COMMANDSTATISTICS WHERE INTERNAL = 'NO' AND EXECUTECOUNT > 0 {rest}"
        )
    };
    Log {
        source: "SYSINFO.COMMANDSTATISTICS",
        sql: sql(&format!("ORDER BY EXECUTETIME DESC LIMIT {MAX_ENTRIES}")),
        older: Some(sql(&format!("AND ROWNO <= {MAX_ENTRIES}"))),
        needs: "un usuario administrador de la base y MaxDB 7.8 o posterior",
        empty: Some("La caché de comandos está vacía: hace falta SharedSQL = YES."),
        ..Default::default()
    }
}

fn ignite(src: &mut dyn Source) -> Result<Log> {
    const VIEW: &str = "SYS.SQL_QUERIES_HISTORY";
    let c = Columns::of(src, VIEW)?;
    if c.name("DURATION_TOTAL").is_none() {
        return Err(Error::Query(
            "esta versión no suma la duración de cada consulta (DURATION_TOTAL)".into(),
        ));
    }
    Ok(Log {
        source: VIEW,
        sql: format!(
            "SELECT SQL AS TXT, EXECUTIONS AS RUNS, DURATION_TOTAL AS MS, DURATION_MAX AS MAXMS, LAST_START_TIME AS STARTED
  FROM {VIEW} WHERE EXECUTIONS > 0 ORDER BY DURATION_TOTAL DESC LIMIT {MAX_ENTRIES}"
        ),
        needs: "una versión de Ignite 2 con DURATION_TOTAL en SYS.SQL_QUERIES_HISTORY",
        ..Default::default()
    })
}

/// What's asked of a log: from when and to when, epoch ms.
struct Period {
    from: Option<i64>,
    to: Option<i64>,
}

impl Period {
    /// ` AND column >= … AND column <= …`, each limit through `lit`.
    fn filter(&self, column: &str, lit: impl Fn(i64) -> String) -> String {
        let mut out = String::new();
        if let Some(t) = self.from {
            out.push_str(&format!(" AND {column} >= {}", lit(t)));
        }
        if let Some(t) = self.to {
            out.push_str(&format!(" AND {column} <= {}", lit(t)));
        }
        out
    }
}

fn informix(opts: &TopStatementsOptions, w: &Period) -> Log {
    Log {
        source: "sysmaster:syssqltrace",
        sql: format!(
            "SELECT FIRST {MAX_RUNS} sql_statement AS txt, TRIM(sql_database) AS db, sql_runtime * 1000 AS ms,
       sql_actualrows AS nrows, sql_bfreads AS lreads, sql_pgreads AS preads, sql_lockwttime * 1000 AS lockms,
       sql_totaliowaits * 1000 AS diskms, sql_finishtime AS started
  FROM sysmaster:syssqltrace WHERE sql_finishtime > 0{t}{db} ORDER BY sql_runtime DESC",
            t = w.filter("sql_finishtime", |t| (t / 1000).to_string()),
            db = in_db(Eng::Informix, "sql_database", opts),
        ),
        since: Some("SELECT MIN(sql_finishtime) FROM sysmaster:syssqltrace WHERE sql_finishtime > 0".into()),
        runs: true,
        needs: "permiso para leer la base sysmaster",
        empty: Some("El rastreo de SQL no tiene consultas de este período: se activa con SQLTRACE en el onconfig (o con la función task de sysadmin) y guarda solo las últimas."),
        ..Default::default()
    }
}

fn teradata(opts: &TopStatementsOptions, w: &Period, clock: Clock) -> Log {
    Log {
        source: "DBC.QryLogV",
        sql: format!(
            "SELECT TOP {MAX_RUNS} CAST(COALESCE(s.SqlTextInfo, q.QueryText) AS VARCHAR({MAX_TEXT})) AS TXT,
       TRIM(q.DefaultDatabase) AS DB, q.StartTime AS STARTED,
       (EXTRACT(DAY FROM ((q.FirstRespTime - q.StartTime) DAY(4) TO SECOND(6))) * 86400.000
        + EXTRACT(HOUR FROM ((q.FirstRespTime - q.StartTime) DAY(4) TO SECOND(6))) * 3600
        + EXTRACT(MINUTE FROM ((q.FirstRespTime - q.StartTime) DAY(4) TO SECOND(6))) * 60
        + EXTRACT(SECOND FROM ((q.FirstRespTime - q.StartTime) DAY(4) TO SECOND(6)))) * 1000 AS MS,
       q.AMPCPUTime * 1000 AS CPU, q.NumResultRows AS NROWS, q.TotalIOCount AS LREADS, q.ReqPhysIO AS PREADS
  FROM DBC.QryLogV q
  LEFT JOIN DBC.QryLogSqlV s ON s.ProcID = q.ProcID AND s.QueryID = q.QueryID AND s.SqlRowNo = 1
 WHERE q.FirstRespTime IS NOT NULL{t}{db} ORDER BY MS DESC",
            t = w.filter("q.StartTime", |t| format!("TIMESTAMP '{}'", clock.local(t))),
            db = in_db(Eng::Teradata, "q.DefaultDatabase", opts),
        ),
        since: Some("SELECT MIN(StartTime) FROM DBC.QryLogV".into()),
        runs: true,
        needs: "el permiso SELECT sobre DBC.QryLogV y DBC.QryLogSqlV",
        empty: Some("El registro de consultas (DBQL) no tiene nada de este período: lo activa un administrador con BEGIN QUERY LOGGING."),
        note: Some("El registro de consultas (DBQL) se escribe cada diez minutos por defecto, y solo tiene a los usuarios para los que está activado."),
        ..Default::default()
    }
}

fn vertica(w: &Period) -> Log {
    let sql = |cpu: &str, join: &str| {
        format!(
            "SELECT LEFT(r.request, {MAX_TEXT}) AS TXT, r.request_duration_ms AS MS, {cpu} AS CPU,
       EXTRACT(EPOCH FROM r.start_timestamp) AS STARTED
  FROM v_monitor.query_requests r{join}
 WHERE NOT r.is_executing{t} ORDER BY r.request_duration_ms DESC LIMIT {MAX_RUNS}",
            t = w.filter("EXTRACT(EPOCH FROM r.start_timestamp)", |t| {
                format!("{}.{:03}", t.div_euclid(1000), t.rem_euclid(1000))
            }),
        )
    };
    Log {
        source: "v_monitor.query_requests",
        sql: sql(
            "c.cpu",
            "
  LEFT JOIN (SELECT transaction_id, statement_id, SUM(cpu_cycles_us) / 1000 AS cpu
               FROM v_monitor.query_consumption GROUP BY 1, 2) c
    ON c.transaction_id = r.transaction_id AND c.statement_id = r.statement_id",
        ),
        older: Some(sql("NULL", "")),
        since: Some("SELECT EXTRACT(EPOCH FROM MIN(start_timestamp)) FROM v_monitor.query_requests".into()),
        runs: true,
        needs: "permiso para leer v_monitor.query_requests",
        note: Some("Sin el rol dbadmin o sysmonitor, Vertica solo muestra las consultas del usuario conectado."),
        ..Default::default()
    }
}

fn exasol(w: &Period, clock: Clock) -> Log {
    Log {
        source: "EXA_DBA_AUDIT_SQL",
        sql: format!(
            "SELECT SUBSTR(SQL_TEXT, 1, {MAX_TEXT}) AS TXT, DURATION * 1000 AS MS, ROW_COUNT AS NROWS, START_TIME AS STARTED
  FROM EXA_STATISTICS.EXA_DBA_AUDIT_SQL
 WHERE COMMAND_CLASS <> 'TRANSACTION'{t} ORDER BY DURATION DESC LIMIT {MAX_RUNS}",
            t = w.filter("START_TIME", |t| format!("TIMESTAMP '{}'", clock.local(t))),
        ),
        since: Some("SELECT MIN(START_TIME) FROM EXA_STATISTICS.EXA_DBA_AUDIT_SQL".into()),
        runs: true,
        needs: "el permiso SELECT ANY DICTIONARY",
        empty: Some("La auditoría no tiene consultas de este período: se activa en la configuración de la base (Auditing)."),
        ..Default::default()
    }
}

fn netezza(opts: &TopStatementsOptions, w: &Period, clock: Clock) -> Log {
    Log {
        source: "_V_QRYHIST",
        sql: format!(
            "SELECT SUBSTR(QH_SQL, 1, {MAX_TEXT}) AS TXT, QH_DATABASE AS DB, EXTRACT(EPOCH FROM (QH_TEND - QH_TSTART)) * 1000 AS MS,
       QH_RESROWS AS NROWS, QH_TSTART AS STARTED
  FROM _V_QRYHIST WHERE QH_TEND >= QH_TSTART{t}{db} ORDER BY MS DESC LIMIT {MAX_RUNS}",
            t = w.filter("QH_TSTART", |t| format!("CAST('{}' AS TIMESTAMP)", clock.local(t))),
            db = in_db(Eng::Netezza, "QH_DATABASE", opts),
        ),
        since: Some("SELECT MIN(QH_TSTART) FROM _V_QRYHIST".into()),
        runs: true,
        needs: "permiso para leer _V_QRYHIST",
        note: Some("Netezza guarda en _V_QRYHIST solo las últimas consultas, y muestra las de otros usuarios a quien tiene permiso sobre ellos."),
        ..Default::default()
    }
}

fn dameng(src: &mut dyn Source, w: &Period, clock: Clock) -> Result<Log> {
    const VIEW: &str = "V$SQL_HISTORY";
    let c = Columns::of(src, VIEW)?;
    let date = |t| format!("TO_DATE('{}', 'YYYY-MM-DD HH24:MI:SS')", clock.local(t));
    Ok(Log {
        source: VIEW,
        sql: format!(
            "SELECT TOP {MAX_RUNS} TOP_SQL_TEXT AS TXT, TIME_USED / 1000.0 AS MS, {rows} AS NROWS, {l} AS LREADS, {p} AS PREADS,
       START_TIME AS STARTED
  FROM {VIEW} WHERE TOP_SQL_TEXT IS NOT NULL{t} ORDER BY TIME_USED DESC",
            rows = c.expr("AFFECTED_ROWS", "{}"),
            l = c.expr("N_LOGIC_READ", "{}"),
            p = c.expr("N_PHY_READ", "{}"),
            t = w.filter("START_TIME", date),
        ),
        since: Some(format!("SELECT MIN(START_TIME) FROM {VIEW}")),
        runs: true,
        needs: "permiso para leer V$SQL_HISTORY",
        empty: Some("El historial de SQL no tiene nada de este período: hace falta ENABLE_MONITOR = 1, y guarda las últimas SQL_HISTORY_CNT sentencias."),
        ..Default::default()
    })
}

fn ocient(opts: &TopStatementsOptions, w: &Period, clock: Clock) -> Log {
    Log {
        source: "sys.completed_queries",
        sql: format!(
            "SELECT SUBSTRING(sql, 1, {MAX_TEXT}) AS TXT, database_name AS DB, total_time AS MS, rows_returned AS NROWS, timestamp_start AS STARTED
  FROM sys.completed_queries WHERE total_time IS NOT NULL{t}{db} ORDER BY total_time DESC LIMIT {MAX_RUNS}",
            t = w.filter("timestamp_start", |t| format!("CAST('{}' AS TIMESTAMP)", clock.local(t))),
            db = in_db(Eng::Ocient, "database_name", opts),
        ),
        since: Some("SELECT MIN(timestamp_start) FROM sys.completed_queries".into()),
        runs: true,
        needs: "permiso para leer sys.completed_queries",
        ..Default::default()
    }
}

fn monetdb(w: &Period, clock: Clock) -> Log {
    Log {
        source: "sys.querylog_calls",
        sql: format!(
            "SELECT SUBSTRING(q.query, 1, {MAX_TEXT}) AS TXT, c.run / 1000.0 AS MS, c.tuples AS NROWS, c.\"start\" AS STARTED
  FROM sys.querylog_calls c JOIN sys.querylog_catalog q ON q.id = c.id
 WHERE c.run IS NOT NULL{t} ORDER BY c.run DESC LIMIT {MAX_RUNS}",
            t = w.filter("c.\"start\"", |t| format!("CAST('{}' AS TIMESTAMP)", clock.local(t))),
        ),
        since: Some("SELECT MIN(\"start\") FROM sys.querylog_calls".into()),
        runs: true,
        needs: "un usuario administrador (sysadmin)",
        empty: Some("El registro de consultas no tiene nada de este período: un administrador lo activa con CALL sys.querylog_enable()."),
        ..Default::default()
    }
}

/// The view takes its period as parameters written as equalities.
fn virtuoso(w: &Period, clock: Clock) -> Log {
    let mut t = String::new();
    for (name, at) in [("qrl_start_dt", w.from), ("qrl_end_dt", w.to)] {
        if let Some(at) = at {
            t.push_str(&format!(
                " AND {name} = CAST('{}' AS DATETIME)",
                clock.local(at)
            ));
        }
    }
    let sql = |max: usize, text: &str| {
        format!(
            "SELECT TOP {max} ql_plan_hash AS PLANID, {text} AS TXT, ql_rt_msec AS MS, ql_rows_affected AS NROWS,
       ql_rnd_rows + ql_seq_rows AS EXAMINED, ql_disk_reads AS PREADS, ql_start_dt AS STARTED
  FROM DB.DBA.SYS_QUERY_LOG WHERE ql_text IS NOT NULL{t} ORDER BY ql_rt_msec DESC"
        )
    };
    Log {
        source: "DB.DBA.SYS_QUERY_LOG",
        sql: sql(MAX_RUNS, &format!("SUBSTRING(ql_text, 1, {MAX_TEXT})")),
        // Where the text is a LONG that can't be cut: fewer runs.
        older: Some(sql(MAX_ENTRIES, "ql_text")),
        older_max: Some(MAX_ENTRIES),
        runs: true,
        needs: "un usuario administrador (dba) y el registro de consultas activado (QueryLog en virtuoso.ini)",
        empty: Some("El registro de consultas no tiene nada de este período: se activa con QueryLog en virtuoso.ini."),
        ..Default::default()
    }
}

/// Impala's and Hive's history have the same columns. They're tables of the
/// warehouse, so they're never read without a period.
fn warehouse(e: Eng, opts: &TopStatementsOptions, w: &Period, now: i64) -> Log {
    let w = Period {
        from: w.from.or(Some(w.to.unwrap_or(now) - DAY)),
        to: w.to,
    };
    let impala = e == Eng::Impala;
    let table = if impala {
        "sys.impala_query_log"
    } else {
        "sys.query_history"
    };
    Log {
        source: table,
        sql: format!(
            "SELECT SUBSTR(`sql`, 1, {MAX_TEXT}) AS txt, db_name AS db, total_time_ms AS ms, {rows} AS nrows,
       CAST(start_time_utc AS STRING) AS started
  FROM {table} WHERE total_time_ms IS NOT NULL{t}{db} ORDER BY ms DESC LIMIT {MAX_RUNS}",
            rows = if impala { "num_rows_fetched" } else { "CAST(NULL AS BIGINT)" },
            t = w.filter("start_time_utc", |t| format!("CAST('{}' AS TIMESTAMP)", stamp(t))),
            db = in_db(e, "db_name", opts),
        ),
        runs: true,
        needs: if impala {
            "permiso para leer sys.impala_query_log y arrancar Impala con --enable_workload_mgmt=true"
        } else {
            "permiso para leer sys.query_history y la opción hive.query.history.enabled = true (Hive 4.1 o posterior)"
        },
        note: Some("El servidor escribe este historial por tandas: las consultas de los últimos minutos pueden no estar."),
        ..Default::default()
    }
}

fn log(p: &Preset, src: &mut dyn Source, opts: &TopStatementsOptions, clock: Clock) -> Result<Log> {
    let w = Period {
        from: opts.from,
        to: opts.to,
    };
    Ok(match eng(p) {
        Eng::Db2 => db2(opts),
        Eng::Ase => ase(src, opts)?,
        Eng::Iris => iris(src)?,
        Eng::NuoDb => nuodb(),
        Eng::MaxDb => maxdb(),
        Eng::Ignite => ignite(src)?,
        Eng::Informix => informix(opts, &w),
        Eng::Teradata => teradata(opts, &w, clock),
        Eng::Vertica => vertica(&w),
        Eng::Exasol => exasol(&w, clock),
        Eng::Netezza => netezza(opts, &w, clock),
        Eng::Dameng => dameng(src, &w, clock)?,
        Eng::Ocient => ocient(opts, &w, clock),
        Eng::MonetDb => monetdb(&w, clock),
        Eng::Virtuoso => virtuoso(&w, clock),
        e @ (Eng::Impala | Eng::Hive) => warehouse(e, opts, &w, clock.now),
        _ => {
            return Err(Error::Unsupported(
                unsupported_reason(p).unwrap_or_default().into(),
            ))
        }
    })
}

/// ASE's and Informix's default: `"…"` is a string, which the dialect reads
/// as a name.
fn double_quotes_are_strings(p: &Preset) -> bool {
    matches!(eng(p), Eng::Ase | Eng::Informix)
}

/// `text` with its strings as `?` and the rest as it is: a stored plan, or
/// a statement whose `"…"` are strings.
pub fn without_strings(text: &str, dialect: &ScriptDialect, double: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut end = 0;
    for t in name_tokens(text, dialect) {
        let raw = &text[t.start..t.end];
        if t.kind == TokenKind::String || (double && raw.starts_with('"')) {
            out.push_str(&text[end..t.start]);
            out.push('?');
            end = t.end;
        }
    }
    out.push_str(&text[end..]);
    out
}

fn entries(p: &Preset, dialect: &ScriptDialect, s: &Set, clock: Clock) -> Vec<Entry> {
    let as_written = |mut t: String| {
        // Not every engine can cut it in the query.
        if let Some((end, _)) = t.char_indices().nth(MAX_TEXT) {
            t.truncate(end);
        }
        match double_quotes_are_strings(p) {
            true => without_strings(&t, dialect, true),
            false => t,
        }
    };
    (0..s.rows.len())
        .map(|r| {
            let num = |c: &str| s.get(r, c).and_then(parse);
            let text = |c: &str| s.get(r, c).map(str::to_string);
            let wait = |c: &str, category, name: &str| {
                num(c).filter(|ms| *ms > 0.0).map(|ms| StatementWait {
                    category,
                    name: name.into(),
                    ms,
                })
            };
            Entry {
                id: text("ID"),
                text: text("TXT").map(as_written).unwrap_or_default(),
                database: text("DB"),
                runs: if s.has("RUNS") {
                    num("RUNS").unwrap_or(0.0).max(0.0) as u64
                } else {
                    1
                },
                ms: num("MS").unwrap_or(0.0).max(0.0),
                max_ms: num("MAXMS"),
                cpu_ms: num("CPU"),
                rows: num("NROWS").filter(|n| *n >= 0.0),
                rows_examined: num("EXAMINED"),
                logical_reads: num("LREADS"),
                physical_reads: num("PREADS"),
                last_run: s.get(r, "STARTED").and_then(|t| clock.epoch(t)),
                waits: [
                    wait("LOCKMS", WaitCategory::Lock, "LOCK_WAIT_TIME"),
                    wait("DISKMS", WaitCategory::Disk, "READ_TIME"),
                    wait("LOGMS", WaitCategory::Log, "LOG_WAIT_TIME"),
                ]
                .into_iter()
                .flatten()
                .collect(),
                // Db2's DDL has plan 0.
                plan: text("PLANID").filter(|p| p != "0"),
            }
        })
        .collect()
}

pub fn collect(
    p: &Preset,
    dialect: &ScriptDialect,
    src: &mut dyn Source,
    opts: &TopStatementsOptions,
) -> Result<TopStatements> {
    collect_at(p, dialect, src, opts, utc_now())
}

fn collect_at(
    p: &Preset,
    dialect: &ScriptDialect,
    src: &mut dyn Source,
    opts: &TopStatementsOptions,
    now: i64,
) -> Result<TopStatements> {
    if let Some(why) = unsupported_reason(p) {
        return Err(Error::Unsupported(why.into()));
    }
    let e = eng(p);
    let one = |src: &mut dyn Source, sql: &str| -> Result<Option<String>> {
        match src.query(sql) {
            Ok(s) => Ok(s.at(0, 0).map(str::to_string)),
            Err(e) if e.is_query() => Ok(None),
            Err(e) => Err(e),
        }
    };
    let server = match clock_sql(e) {
        Some(sql) => one(src, sql)?.and_then(|t| naive_ms(&t)),
        None => None,
    };
    let clock = Clock::new(server, now);
    let mut out = TopStatements {
        support: support(p).unwrap_or_default(),
        read_at: Some(clock.now),
        ..Default::default()
    };
    let log = match log(p, src, opts, clock) {
        Ok(l) => l,
        Err(e) if e.is_query() => {
            out.notes.push(format!(
                "No se pudieron leer las estadísticas de las consultas: {e}"
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    out.source = log.source.into();
    let mut max = MAX_RUNS;
    let mut read = src.query(&log.sql);
    if let (Err(e), Some(older)) = (&read, &log.older) {
        if e.is_query() {
            read = src.query(older);
            max = log.older_max.unwrap_or(max);
        }
    }
    let set = match read {
        Ok(s) => s,
        Err(e) if e.is_query() => {
            out.notes.push(format!(
                "No se pudo leer {} ({e}): hace falta {}.",
                log.source, log.needs
            ));
            return Ok(out);
        }
        Err(e) => return Err(e),
    };
    let cut = log.runs && set.rows.len() >= max;
    let empty = set.rows.is_empty();
    out.statements = tally::top(entries(p, dialect, &set, clock), dialect, !cut, opts);
    if cut {
        out.notes.push(format!(
            "El período tiene muchas ejecuciones: se cuentan las {MAX_RUNS} más largas.",
            MAX_RUNS = max
        ));
    }
    if empty {
        out.notes.extend(log.empty.map(String::from));
    }
    out.notes.extend(log.note.map(String::from));
    if let Some(sql) = &log.since {
        out.since = one(src, sql)?.and_then(|t| clock.epoch(&t));
    }
    if let Some(sql) = log.counters {
        out.counters_since = one(src, sql)?.and_then(|t| clock.epoch(&t));
        out.since = out.counters_since;
    }
    if e == Eng::NuoDb {
        out.counters_since = Some(clock.now - clock.now.rem_euclid(3_600_000));
        out.since = out.counters_since;
    }
    Ok(out)
}

// ------------------------------------------------------------------- plans

/// A decimal id the way the engine writes it, sign included.
fn number_id(id: &str) -> Result<i64> {
    id.trim()
        .parse()
        .map_err(|_| Error::Query(format!("«{id}» no es el id de una consulta")))
}

/// The query for the plan's text, one column (IRIS).
pub fn plan_text_sql(p: &Preset, which: &StatementPlanRef) -> Result<String> {
    Ok(match eng(p) {
        Eng::Iris => {
            let id = which.statement.trim();
            let ok = (1..=258).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b));
            if !ok {
                return Err(Error::Query(format!("«{id}» no es el id de una consulta")));
            }
            format!("SELECT Plan FROM INFORMATION_SCHEMA.STATEMENTS WHERE Hash = '{id}'")
        }
        _ => {
            return Err(Error::Unsupported(
                "este motor no guarda los planes de las consultas".into(),
            ))
        }
    })
}

/// Db2: the cache entry whose section holds the plan, and its text.
pub fn db2_entry_sql(which: &StatementPlanRef) -> Result<String> {
    let plan = match &which.plan {
        Some(id) => format!(" AND PLANID = {}", number_id(id)?),
        None => String::new(),
    };
    Ok(format!(
        "SELECT HEX(EXECUTABLE_ID) AS X, CAST(SUBSTR(STMT_TEXT, 1, {MAX_TEXT}) AS VARCHAR({MAX_TEXT})) AS TXT
  FROM TABLE(MON_GET_PKG_CACHE_STMT(NULL, NULL, NULL, -2))
 WHERE STMTID = {}{plan} ORDER BY LAST_METRICS_UPDATE DESC FETCH FIRST 1 ROW ONLY",
        number_id(&which.statement)?
    ))
}

#[cfg(test)]
#[path = "top_statements_tests.rs"]
mod tests;
