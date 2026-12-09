//! "Comparar configuración" opens the settings script
//! (`Driver::settings_script`) in a query tab, its statements joined by
//! `\n{script_separator}\n` when the driver has a separator and by a blank
//! line otherwise (web/src/composables/syncScriptText.ts), and the user runs
//! that tab through `Driver::split_script`. Every statement must come back
//! as a unit of its own: on an engine whose splitter cuts on `;`, a
//! statement without one would reach the server glued to the next.
//!
//! Every driver that offers the script is covered: with realistic changes
//! that yield at least two statements, or in [`FEWER_THAN_TWO`] with the
//! reason it can't. The hostile test also covers those of
//! [`FEWER_THAN_TWO`] listed in [`one_statement_for`].

use dbine_driver::settings::{
    ExtensionChange, SettingChange, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE,
    EXTENSION_UPDATE, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::Driver;

/// Drivers whose script can't hold two statements: what they change goes
/// in one request, or only a file, a flag or a console changes it.
const FEWER_THAN_TWO: &[(&str, &str)] = &[
    (
        "etcd",
        "only `auth enable`/`auth disable` run; the rest are command-line flags (warnings)",
    ),
    (
        "qdrant",
        "every quota goes in one `PUT /quotas` request; the rest is its config file",
    ),
    (
        "athena",
        "workgroup settings change in the console or the API (warnings); a database's \
         properties go in one ALTER DATABASE … SET DBPROPERTIES",
    ),
    (
        "cassandra",
        "server settings are cassandra.yaml (warnings); a keyspace's options go in one \
         ALTER KEYSPACE",
    ),
    (
        "spanner",
        "instance settings are gcloud's (warnings); a database's options go in one \
         ALTER DATABASE … SET OPTIONS",
    ),
    (
        "influxdb",
        "settings are influxd's configuration file (warnings); a bucket's retention is one \
         HTTP request",
    ),
    (
        "influxdb3",
        "settings are influxdb3 serve's options (warnings); a database's retention is one \
         HTTP request",
    ),
    (
        "greptimedb",
        "settings are each node's TOML file (warnings); a database's options go in one \
         ALTER DATABASE",
    ),
    (
        "timeplus",
        "Proton changes no single profile setting by SQL and has no ALTER DATABASE: users.xml \
         and config.xml (warnings)",
    ),
];

fn server(name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: SCOPE_SERVER.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: Some(false),
    }
}

fn database(name: &str, value: Option<&str>) -> SettingChange {
    SettingChange {
        scope: SCOPE_DATABASE.into(),
        name: name.into(),
        value: value.map(str::to_string),
        unit: None,
        restart: None,
    }
}

fn changes(db: Option<&str>, settings: Vec<SettingChange>) -> SettingsChanges {
    SettingsChanges {
        database: db.map(str::to_string),
        settings,
        extensions: vec![],
    }
}

/// Realistic changes for each driver id, taken from each driver's own unit
/// tests: server settings, plus database ones where the engine has them.
/// `None`: the driver isn't covered here (the test fails for it unless it
/// is in [`FEWER_THAN_TWO`]).
fn changes_for(id: &str) -> Option<SettingsChanges> {
    Some(match id {
        "postgres" | "timescaledb" | "alloydb" | "cloudsql_postgres" | "aurora_postgres"
        | "edb" | "fujitsu" | "yugabytedb" | "greenplum" | "cloudberry" | "greengage"
        | "kingbase" | "opengauss" => SettingsChanges {
            database: Some("ventas".into()),
            settings: vec![
                server("work_mem", Some("65536")),
                server(
                    "shared_preload_libraries",
                    Some("pg_stat_statements,auto_explain"),
                ),
                server("statement_timeout", None),
                database("search_path", Some("\"$user\", public")),
                database("connection_limit", Some("50")),
            ],
            extensions: vec![ExtensionChange {
                scope: SCOPE_DATABASE.into(),
                name: "vector".into(),
                kind: "extension".into(),
                version: Some("0.8.0".into()),
                action: EXTENSION_INSTALL.into(),
            }],
        },
        "yellowbrick" => changes(
            Some("dw"),
            vec![
                server("idle_session_timeout", Some("10min")),
                database("connection_limit", Some("20")),
            ],
        ),
        "cockroachdb" => changes(
            Some("ventas"),
            vec![
                server("kv.rangefeed.enabled", Some("true")),
                server("sql.stats.automatic_collection.enabled", None),
                server("num_replicas", Some("5")),
                database("statement_timeout", Some("10s")),
                database("search_path", Some("public, x")),
                database("gc.ttlseconds", Some("600")),
            ],
        ),
        "cratedb" => changes(
            None,
            vec![
                server("stats.jobs_log_size", Some("20000")),
                server("cluster.routing.allocation.enable", None),
            ],
        ),
        "materialize" => changes(
            Some("materialize"),
            vec![
                server("max_tables", Some("400")),
                server("statement_timeout", Some("2 min")),
                database("search_path", Some("public")),
            ],
        ),
        "risingwave" => changes(
            Some("dev"),
            vec![
                server("barrier_interval_ms", Some("500")),
                server("timezone", Some("America/Buenos_Aires")),
                database("checkpoint_frequency", Some("5")),
            ],
        ),
        "dsql" => changes(
            None,
            vec![
                server("dsql.enable_batched_nestloop", Some("on")),
                server("statement_timeout", None),
                server("search_path", Some("\"$user\", public")),
            ],
        ),
        "aurora-mysql" | "cloudsql-mysql" => SettingsChanges {
            // Server variables are the service's parameter groups or flags
            // (warnings).
            database: Some("ventas".into()),
            settings: vec![database("CHARACTER SET", Some("utf8mb4"))],
            extensions: vec![ExtensionChange {
                scope: SCOPE_SERVER.into(),
                name: "file://component_validate_password".into(),
                kind: "component".into(),
                version: None,
                action: EXTENSION_INSTALL.into(),
            }],
        },
        "mysql" | "mariadb" => changes(
            Some("ventas"),
            vec![
                server("max_connections", Some("500")),
                server("sql_mode", Some("STRICT_TRANS_TABLES")),
                server("long_query_time", None),
                database("CHARACTER SET", Some("utf8mb4")),
            ],
        ),
        "singlestore" | "databend" => changes(
            None,
            vec![
                server("max_threads", Some("8")),
                server("timezone", Some("America/Argentina/Buenos_Aires")),
            ],
        ),
        "manticore" => changes(
            None,
            vec![
                server("log_level", Some("debug")),
                server("pseudo_sharding", Some("0")),
            ],
        ),
        "tidb" => changes(
            None,
            vec![
                server("tidb_mem_quota_query", Some("2147483648")),
                server("tidb_txn_mode", Some("optimistic")),
                server("tidb_gc_life_time", None),
                server("tikv.storage.block-cache.capacity", Some("1GiB")),
            ],
        ),
        "oceanbase" => changes(
            None,
            vec![
                server("observer.memory_limit", Some("8G")),
                server("ob_query_timeout", Some("20000000")),
                server("ob_trx_timeout", None),
            ],
        ),
        "doris" | "starrocks" | "velodb" => changes(
            None,
            vec![
                server("fe.qe_max_connection", Some("2048")),
                server("query_timeout", Some("600")),
            ],
        ),
        "oracle" | "oracle_adb" => changes(
            None,
            vec![
                server("open_cursors", Some("500")),
                server("optimizer_mode", Some("FIRST_ROWS")),
                server("nls_date_format", Some("YYYY-MM-DD")),
            ],
        ),
        "snowflake" => changes(
            Some("VENTAS"),
            vec![
                server("STATEMENT_TIMEOUT_IN_SECONDS", Some("3600")),
                server("TIMEZONE", Some("America/Argentina/Buenos_Aires")),
                database("DATA_RETENTION_TIME_IN_DAYS", Some("7")),
            ],
        ),
        "clickhouse" => changes(
            None,
            vec![
                server("max_threads", Some("8")),
                server("log_comment", Some("it's")),
                server("max_block_size", None),
            ],
        ),
        "bigquery" => changes(
            Some("ventas"),
            vec![
                server(
                    "region-us.default_time_zone",
                    Some("America/Argentina/Buenos_Aires"),
                ),
                server("region-us.default_query_job_timeout_ms", Some("1800000")),
                database("max_time_travel_hours", Some("72")),
            ],
        ),
        "trino" | "presto" | "starburst" => changes(
            Some("hive"),
            vec![
                server("join_distribution_type", Some("BROADCAST")),
                server("spill_enabled", Some("true")),
                database("parquet_use_column_names", Some("false")),
            ],
        ),
        "duckdb" | "duckdb_files" => changes(
            Some("memory"),
            vec![
                server("threads", Some("4")),
                server("memory_limit", Some("8.0 GiB")),
                server("TimeZone", None),
            ],
        ),
        "libsql" => changes(
            Some("main"),
            vec![
                database("user_version", Some("3")),
                server("foreign_keys", Some("1")),
            ],
        ),
        "sqlite" => changes(
            Some("main"),
            vec![
                database("journal_mode", Some("WAL")),
                database("user_version", Some("3")),
                server("synchronous", Some("NORMAL")),
            ],
        ),
        "hana" => changes(
            Some("HXE"),
            vec![
                server(
                    "global.ini/memorymanager/global_allocation_limit",
                    Some("65536"),
                ),
                server("indexserver.ini/sql/plan_cache_size", None),
                database("indexserver.ini/sql/sql_executors", Some("8")),
            ],
        ),
        "databricks" | "azure_databricks" => changes(
            Some("ventas"),
            vec![
                database("owner", Some("data eng")),
                database("predictive_optimization", Some("disable")),
            ],
        ),
        "drill" => changes(
            None,
            vec![
                server("planner.width.max_per_node", Some("8")),
                server("exec.enable_union_type", Some("true")),
            ],
        ),
        "dremio" => changes(
            None,
            vec![
                server("planner.width.max_per_node", Some("8")),
                server("planner.enable_join_optimization", Some("false")),
            ],
        ),
        "flightsql" => changes(
            None,
            vec![
                server("planner.slice_target", Some("10000")),
                server("store.json.all_text_mode", Some("true")),
            ],
        ),
        "iotdb" | "timechodb" => changes(
            Some("root.planta"),
            vec![
                server("cluster_name", Some("prod")),
                server("disk_space_warning_threshold", Some("0.05")),
                database("ttl", Some("7d")),
            ],
        ),
        "tdengine" => changes(
            Some("power"),
            vec![
                server("queryPolicy", Some("2")),
                database("keep", Some("365d")),
                database("wal_level", Some("2")),
            ],
        ),
        "influxdb1" => changes(
            Some("telegraf"),
            vec![
                database("rp:autogen:duration", Some("30d")),
                database("rp:old:duration", Some("7d")),
            ],
        ),
        "kdb" => changes(
            None,
            vec![server("\\g", Some("1")), server("\\T", Some("60"))],
        ),
        "ksqldb" => changes(
            None,
            vec![
                server("ksql.streams.commit.interval.ms", Some("1000")),
                server("ksql.output.topic.name.prefix", Some("it's")),
            ],
        ),
        "scylladb" => changes(
            Some("app"),
            vec![
                server("query_tombstone_page_limit", Some("20000")),
                database("durable_writes", Some("false")),
            ],
        ),
        "neo4j" => changes(
            Some("ventas-2"),
            vec![
                server("db.transaction.timeout", Some("30s")),
                server("db.logs.query.threshold", None),
                database("access", Some("read-only")),
            ],
        ),
        "memgraph" => changes(
            None,
            vec![
                server("query.timeout", Some("300")),
                server("storage_mode", Some("IN_MEMORY_ANALYTICAL")),
            ],
        ),
        "mongodb" => changes(
            Some("ventas"),
            vec![
                server("notablescan", Some("true")),
                server("planCacheSize", Some("5%")),
            ],
        ),
        "redis" | "valkey" | "dragonfly" => changes(
            None,
            vec![
                server("maxmemory", Some("104857600")),
                server("maxmemory-policy", Some("allkeys-lru")),
            ],
        ),
        "elasticsearch" | "opensearch" | "opendistro" => changes(
            None,
            vec![
                server("cluster.routing.allocation.disk.watermark.low", Some("80%")),
                server("search.max_buckets", None),
            ],
        ),
        "couchdb" => changes(
            Some("ventas"),
            vec![
                server("couchdb/max_document_size", Some("8000000")),
                server("log/level", Some("warning")),
            ],
        ),
        "solr" => changes(
            None,
            vec![
                server("films/updateHandler.autoCommit.maxTime", Some("20000")),
                server("defaults.collection.numShards", Some("2")),
            ],
        ),
        "cosmosdb" => changes(
            Some("ventas"),
            vec![
                database("autoscaleMaxThroughput", Some("4000")),
                database("items/defaultTtl", Some("3600")),
            ],
        ),
        "dynamodb" => changes(
            None,
            vec![
                database("orders/BillingMode", Some("PAY_PER_REQUEST")),
                database("other/DeletionProtectionEnabled", Some("true")),
            ],
        ),
        "milvus" => changes(
            Some("ventas"),
            vec![
                database("database.replica.number", Some("2")),
                database("database.force.deny.writing", None),
            ],
        ),
        "orientdb" => changes(
            Some("ventas"),
            vec![
                database("timezone", Some("America/Argentina/Buenos_Aires")),
                database("validation", Some("false")),
            ],
        ),
        "lancedb" => changes(
            None,
            vec![
                database("My T/lance.auto_cleanup.interval", Some("20")),
                database("My T/old", None),
            ],
        ),
        "firebird" => changes(
            Some("employee"),
            vec![
                database("linger", Some("60")),
                database("default_sql_security", Some("DEFINER")),
            ],
        ),
        "babelfish" => changes(
            None,
            vec![
                server(
                    "babelfishpg_tsql.escape_hatch_storage_options",
                    Some("strict"),
                ),
                server("babelfishpg_tsql.explain_costs", None),
            ],
        ),
        "fabric" => changes(
            Some("ventas"),
            vec![
                database("MAXDOP", Some("4")),
                database("PARAMETER_SNIFFING", None),
            ],
        ),
        "sqlserver" | "azuresql" => changes(
            Some("ventas"),
            vec![
                server("max server memory (MB)", Some("4096")),
                server("user connections", Some("200")),
            ],
        ),
        "sybase" => changes(
            Some("ventas"),
            vec![
                server("max memory", Some("300000")),
                server("number of user connections", Some("50")),
                database("trunc log on chkpt", Some("true")),
            ],
        ),
        "sqlanywhere" => changes(
            Some("demo"),
            vec![
                server("IdleTimeout", Some("30")),
                database("ansi_nulls", Some("Off")),
            ],
        ),
        "db2" => changes(
            Some("TESTDB"),
            vec![
                server("dft_mon_lock", Some("ON")),
                database("dft_queryopt", Some("3")),
                database("locklist", Some("AUTOMATIC")),
            ],
        ),
        "db2i" => changes(
            None,
            vec![
                server("QMAXSIGN", Some("5")),
                server("QSYSLIBL", Some("QSYS QSYS2 QHLPSYS QUSRSYS")),
            ],
        ),
        "informix" | "gbase8s" => changes(
            Some("ventas"),
            vec![
                server("LOCKS", Some("40000")),
                database("logging", Some("unbuffered")),
            ],
        ),
        "vertica" => changes(
            None,
            vec![
                server("MaxClientSessions", Some("100")),
                server("DefaultIntervalStyle", Some("PLAIN")),
            ],
        ),
        "exasol" => changes(
            None,
            vec![
                server("QUERY_TIMEOUT", Some("120")),
                server("NLS_DATE_FORMAT", Some("DD.MM.YYYY")),
            ],
        ),
        "teradata" => changes(
            Some("ventas"),
            vec![
                database("PERM", Some("2000000000")),
                database("FALLBACK", Some("false")),
            ],
        ),
        "altibase" => changes(
            None,
            vec![
                server("QUERY_TIMEOUT", Some("300")),
                server("DEFAULT_DATE_FORMAT", Some("YYYY-MM-DD")),
            ],
        ),
        "machbase" => changes(
            None,
            vec![
                server("TRACE_LOG_LEVEL", Some("277")),
                server("DEFAULT_DATE_FORMAT", Some("YYYY-MM-DD")),
            ],
        ),
        "dameng" => changes(
            None,
            vec![
                server("SVR_LOG", Some("1")),
                server("SQL_TRACE_MASK", Some("2:3")),
            ],
        ),
        "hive" | "cloudera" | "spark" | "kyuubi" => changes(
            None,
            vec![
                server("hive.exec.parallel", Some("true")),
                server("hive.exec.dynamic.partition.mode", None),
            ],
        ),
        "impala" => changes(
            None,
            vec![server("MEM_LIMIT", Some("2g")), server("MT_DOP", None)],
        ),
        "virtuoso" => changes(
            None,
            vec![
                server("Parameters.NumberOfBuffers", Some("20000")),
                server("Parameters.MaxDirtyBuffers", Some("15000")),
            ],
        ),
        "cubrid" => changes(
            None,
            vec![
                server("lock_timeout", Some("10")),
                server("deadlock_detection_interval_in_secs", Some("2")),
            ],
        ),
        "nuodb" => changes(
            None,
            vec![
                server("IDLE_CONNECTION_TIMEOUT", Some("300")),
                server("DEFAULT_ISOLATION_LEVEL", Some("read_committed")),
            ],
        ),
        "sqream" => changes(
            None,
            vec![
                server("heartbeatTimeout", Some("111")),
                server("varcharEncoding", None),
            ],
        ),
        _ => return None,
    })
}

/// The query tab's text, as web/src/composables/syncScriptText.ts joins it.
fn tab_text(d: &dyn Driver, statements: &[String]) -> String {
    let sep = d.script_separator();
    if sep.is_empty() {
        statements.join("\n\n")
    } else {
        statements.join(&format!("\n{sep}\n"))
    }
}

#[test]
fn every_settings_script_splits_back_into_its_statements() {
    let mut failures = Vec::new();
    let mut tested = 0;
    for d in dbine_drivers::all()
        .iter()
        .filter(|d| d.supports_settings_script())
    {
        let id = d.info().id;
        let listed = FEWER_THAN_TWO.iter().any(|(i, _)| *i == id);
        let Some(changes) = changes_for(id) else {
            if !listed {
                failures.push(format!(
                    "{id}: offers the settings script but is neither tested here nor in FEWER_THAN_TWO"
                ));
            }
            continue;
        };
        if listed {
            failures.push(format!("{id}: tested here and also in FEWER_THAN_TWO"));
            continue;
        }
        let s = match d.settings_script(&changes) {
            Ok(s) => s,
            Err(e) => {
                failures.push(format!("{id}: {e}"));
                continue;
            }
        };
        if s.statements.len() < 2 {
            failures.push(format!(
                "{id}: {} statement(s), want at least 2 (warnings: {:?})",
                s.statements.len(),
                s.warnings
            ));
            continue;
        }
        let text = tab_text(d.as_ref(), &s.statements);
        let units = d.split_script(&text);
        if units.len() != s.statements.len() {
            failures.push(format!(
                "{id}: {} statements came back as {} units:\n{text}\n",
                s.statements.len(),
                units.len()
            ));
        } else if let Some((st, u)) = s
            .statements
            .iter()
            .zip(&units)
            .find(|(st, u)| st.trim_end().trim_end_matches(';').trim_end() != u.text)
        {
            failures.push(format!("{id}: «{st}» came back as «{}»", u.text));
        }
        tested += 1;
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert!(tested > 0);
}

#[test]
fn drivers_listed_without_two_statements_still_offer_the_script() {
    // A stale entry would hide a driver that now yields two statements.
    for (id, _) in FEWER_THAN_TWO {
        let d = dbine_drivers::all()
            .iter()
            .find(|d| d.info().id == *id)
            .unwrap_or_else(|| panic!("{id}: no such driver"));
        assert!(d.supports_settings_script(), "{id}");
    }
}

/// Changes that make a driver of [`FEWER_THAN_TWO`] write its one
/// statement, so the hostile test covers it too.
fn one_statement_for(id: &str) -> Option<SettingsChanges> {
    Some(match id {
        // Every database option goes in one ALTER DATABASE … SET OPTIONS;
        // `read_lease_regions` isn't one of the options Spanner's
        // properties know, so it's written as a plain string.
        "spanner" => changes(
            Some("ventas"),
            vec![
                database("version_retention_period", Some("3d")),
                database("read_lease_regions", Some("us-east1")),
            ],
        ),
        // A database's properties go in one ALTER DATABASE … SET
        // DBPROPERTIES.
        "athena" => changes(
            Some("ventas"),
            vec![
                database("owner", Some("ana")),
                database("tier", Some("gold")),
            ],
        ),
        _ => return None,
    })
}

/// Values a hostile server or snapshot may hold.
const HOSTILE: &[&str] = &[
    "\"x\"; DROP TABLE t; SELECT \"y\"",
    "x'; DROP TABLE t; --",
    "x\\'; DROP TABLE t; --",
    "x`; DROP TABLE t; --",
    "x\n; DROP TABLE t",
    // Comment openers without `;`: the `;` after them is commented out and
    // the next statement is glued on.
    "1--",
    "x --",
    "x /*",
    "x #",
    // A lone trailing backslash escapes the closing quote where backslashes
    // escape.
    "x\\",
];

/// `base` with every value, and extensions installed, updated and removed
/// with `hostile` as their name and version.
fn hostile_changes(base: &SettingsChanges, hostile: &str) -> SettingsChanges {
    let mut changes = base.clone();
    for c in changes.settings.iter_mut().filter(|c| c.value.is_some()) {
        c.value = Some(hostile.to_string());
    }
    for scope in [SCOPE_SERVER, SCOPE_DATABASE] {
        for kind in ["extension", "plugin", "component", "module"] {
            for action in [EXTENSION_INSTALL, EXTENSION_UPDATE, EXTENSION_REMOVE] {
                changes.extensions.push(ExtensionChange {
                    scope: scope.into(),
                    name: hostile.into(),
                    kind: kind.into(),
                    version: Some(hostile.into()),
                    action: action.into(),
                });
                // A plain name with a hostile version.
                changes.extensions.push(ExtensionChange {
                    scope: scope.into(),
                    name: "vector".into(),
                    kind: kind.into(),
                    version: Some(hostile.into()),
                    action: action.into(),
                });
            }
        }
    }
    changes
}

/// `base` with `hostile` at the end of every setting's name (a name the
/// driver doesn't know is still written by some, after a check).
fn hostile_names(base: &SettingsChanges, hostile: &str) -> SettingsChanges {
    let mut changes = base.clone();
    for c in &mut changes.settings {
        c.name.push_str(hostile);
    }
    changes
}

#[test]
fn a_hostile_value_never_adds_a_statement() {
    // Values, setting names, extension names and versions come from another
    // server or a snapshot: whatever they hold, each statement still comes
    // back as one unit, with its own text. The script goes twice, so a
    // statement that swallows what follows it shows even when the script
    // has only one.
    let mut failures = Vec::new();
    let mut tested = Vec::new();
    for d in dbine_drivers::all()
        .iter()
        .filter(|d| d.supports_settings_script())
    {
        let id = d.info().id;
        let Some(base) = changes_for(id).or_else(|| one_statement_for(id)) else {
            continue;
        };
        tested.push(id);
        for value in HOSTILE {
            for (what, changes) in [
                ("values", hostile_changes(&base, value)),
                ("names", hostile_names(&base, value)),
            ] {
                let Ok(s) = d.settings_script(&changes) else {
                    continue;
                };
                let twice: Vec<String> =
                    s.statements.iter().chain(&s.statements).cloned().collect();
                let units = d.split_script(&tab_text(d.as_ref(), &twice));
                if units.len() != twice.len() {
                    failures.push(format!(
                        "{id} with {value:?} in the {what}: {} statements came back as {} \
                         units: {:?}",
                        twice.len(),
                        units.len(),
                        s.statements
                    ));
                } else if let Some((st, u)) = twice
                    .iter()
                    .zip(&units)
                    .find(|(st, u)| st.trim_end().trim_end_matches(';').trim_end() != u.text)
                {
                    failures.push(format!(
                        "{id} with {value:?} in the {what}: «{st}» came back as «{}»",
                        u.text
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    assert!(tested.contains(&"spanner"), "{tested:?}");
    assert!(tested.contains(&"athena"), "{tested:?}");
}
