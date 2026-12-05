//! TiDB: its system variables (`SHOW GLOBAL VARIABLES` for the values,
//! `information_schema.VARIABLES_INFO` for their scope, default and range;
//! the no-op ones kept only for MySQL compatibility are left out) and the
//! configuration of every instance of the cluster (`SHOW CONFIG`: TiDB,
//! TiKV, PD, TiFlash), as `<type>.<item>`. TiDB's version and edition come
//! from `tidb_version()`.
//!
//! Script: `SET GLOBAL` (TiDB keeps it for the whole cluster, except the
//! instance's own variables), `SET CONFIG tikv | pd | tiflash` for the
//! configuration that changes online; TiDB's own configuration only in its
//! file, with a restart.

use super::{names, plain_name, read_optional, read_or_note, value_sql, ServerSettings};
use crate::session::{at, lit, named, MySqlSession};
use dbine_driver::settings::{ExtensionChange, Setting, SettingChange};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Result, SyncScript};
use std::collections::HashMap;

/// The instance's variables (`VARIABLE_SCOPE` `INSTANCE`, 8.5): `SET
/// GLOBAL` changes only the TiDB of the connection, and only until it
/// restarts.
const INSTANCE: &str = "\
    ddl_slow_threshold max_connections plugin_dir plugin_load \
    tidb_check_mb4_value_in_utf8 tidb_enable_collect_execution_info tidb_enable_ddl \
    tidb_enable_slow_log tidb_enable_stats_owner tidb_expensive_query_time_threshold \
    tidb_expensive_txn_time_threshold tidb_force_priority tidb_general_log \
    tidb_log_file_max_days tidb_pprof_sql_cpu tidb_rc_read_check_ts \
    tidb_record_plan_in_slow_log tidb_service_scope tidb_slow_log_threshold \
    tidb_stmt_summary_enable_persistent tidb_stmt_summary_file_max_backups \
    tidb_stmt_summary_file_max_days tidb_stmt_summary_file_max_size \
    tidb_stmt_summary_filename";

/// The instance types `SHOW CONFIG` reports.
const COMPONENTS: &[&str] = &["tidb", "tikv", "pd", "tiflash"];

/// `Release Version: v8.5.3` and `Edition: Community` of `tidb_version()`.
fn version_lines(text: &str) -> (Option<String>, Option<String>) {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(key))
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    };
    (field("Release Version:"), field("Edition:"))
}

pub(super) async fn read(s: &mut MySqlSession, out: &mut ServerSettings) -> Result<()> {
    if let Some(rows) = read_optional(s, "SELECT tidb_version()").await? {
        let text = rows.first().and_then(|r| at(r, 0)).unwrap_or_default();
        let (version, edition) = version_lines(&text);
        out.version = version.unwrap_or_default();
        out.edition = edition;
    }
    let values: HashMap<String, Option<String>> = match read_or_note(
        s,
        "SHOW GLOBAL VARIABLES",
        out,
        "las variables del servidor",
    )
    .await?
    {
        Some(rows) => rows
            .iter()
            .filter_map(|r| at(r, 0).map(|n| (n, at(r, 1))))
            .collect(),
        None => HashMap::new(),
    };
    if out.version.is_empty() {
        // `8.0.11-TiDB-v8.5.3`
        out.version = values
            .get("version")
            .cloned()
            .flatten()
            .map(|v| v.rsplit('-').next().unwrap_or(&v).to_string())
            .unwrap_or_default();
    }
    let sql = "SELECT VARIABLE_NAME, VARIABLE_SCOPE, DEFAULT_VALUE, MIN_VALUE, MAX_VALUE, \
               POSSIBLE_VALUES, IS_NOOP FROM information_schema.VARIABLES_INFO \
               WHERE VARIABLE_SCOPE <> 'SESSION' ORDER BY VARIABLE_NAME";
    match read_optional(s, sql).await? {
        Some(rows) if !rows.is_empty() => {
            for r in rows {
                let Some(name) = at(&r, 0) else { continue };
                // The no-ops (MySQL's names TiDB accepts and ignores) and
                // the whole configuration as JSON (`SHOW CONFIG` has it).
                if at(&r, 6).as_deref() == Some("YES") || name == "tidb_config" {
                    continue;
                }
                let scope = at(&r, 1).unwrap_or_default();
                let default = at(&r, 2);
                let kind = if at(&r, 5).is_some_and(|p| !p.is_empty()) {
                    Some("enum")
                } else if at(&r, 3).is_some() || at(&r, 4).is_some() {
                    Some("integer")
                } else if matches!(default.as_deref(), Some("ON" | "OFF")) {
                    Some("bool")
                } else {
                    None
                };
                let fixed = scope == "NONE";
                out.settings.push(Setting {
                    category: Some(
                        if scope == "INSTANCE" {
                            "Variables de la instancia"
                        } else {
                            "Variables"
                        }
                        .into(),
                    ),
                    kind: kind.map(str::to_string),
                    default,
                    restart: (!fixed).then_some(false),
                    read_only: fixed,
                    ..Setting::server(name.clone(), values.get(&name).cloned().flatten())
                });
            }
        }
        _ => {
            let mut all: Vec<_> = values.into_iter().collect();
            all.sort();
            for (name, value) in all {
                if name != "tidb_config" {
                    out.settings.push(Setting::server(name, value));
                }
            }
        }
    }
    if let Some(rows) = read_or_note(
        s,
        "SHOW CONFIG",
        out,
        "la configuración de las instancias (SHOW CONFIG, requiere el privilegio CONFIG)",
    )
    .await?
    {
        let mut items = Vec::new();
        for r in rows {
            let (Some(kind), Some(item)) = (named(&r, &["Type"]), named(&r, &["Name"])) else {
                continue;
            };
            items.push(Setting {
                category: Some(kind.clone()),
                source: Some("SHOW CONFIG".into()),
                // TiDB's own configuration changes only with a restart;
                // TiKV's, PD's and TiFlash's, some of it online.
                restart: (kind == "tidb").then_some(true),
                ..Setting::server(format!("{kind}.{item}"), named(&r, &["Value"]))
            });
        }
        super::merge_instances(items, out, "TiDB, TiKV, PD o TiFlash");
    }
    Ok(())
}

/// A value for `SET CONFIG`: numbers and `true` / `false` as they are,
/// anything else (`1GiB`, `10s`, a path) as a string.
fn config_value(value: &str) -> String {
    if super::is_number(value) || matches!(value, "true" | "false") {
        value.to_string()
    } else {
        lit(value)
    }
}

pub(super) fn script(
    settings: &[&SettingChange],
    extensions: &[ExtensionChange],
    out: &mut SyncScript,
) {
    let mut own_file = Vec::new();
    let mut online = false;
    let mut instance = Vec::new();
    for c in settings {
        let name = c.name.as_str();
        if let Some((component, item)) =
            name.split_once('.').filter(|(k, _)| COMPONENTS.contains(k))
        {
            if component == "tidb" {
                own_file.push(c.name.clone());
                continue;
            }
            let Some(value) = &c.value else {
                out.warnings.push(format!(
                    "«{name}»: SET CONFIG no vuelve un ítem a su valor por defecto; indicá el \
                     valor: quedó afuera."
                ));
                continue;
            };
            out.statements.push(format!(
                "SET CONFIG {component} {} = {}",
                quote_ident(Quote::Backtick, item),
                config_value(value)
            ));
            online = true;
            continue;
        }
        if !plain_name(name) {
            out.warnings.push(format!(
                "«{name}» no es un nombre de variable: quedó afuera."
            ));
            continue;
        }
        if super::listed(INSTANCE, name) {
            instance.push(c.name.clone());
        }
        out.statements.push(format!(
            "SET GLOBAL {name} = {}",
            c.value.as_deref().map_or("DEFAULT".into(), value_sql)
        ));
    }
    if !own_file.is_empty() {
        out.warnings.push(format!(
            "La configuración propia de TiDB solo se cambia en su archivo (tidb.toml; con TiUP, \
             `tiup cluster edit-config` y `tiup cluster reload`) y con un reinicio: {}. \
             Quedaron afuera.",
            names(&own_file)
        ));
    }
    if online {
        out.warnings.push(
            "SET CONFIG cambia todas las instancias de ese tipo (TiKV, PD o TiFlash) y falla con \
             los ítems que no se cambian en línea. Con TiUP, repetí el cambio en `tiup cluster \
             edit-config`: si no, el próximo `reload` lo pisa."
                .into(),
        );
    }
    if !instance.is_empty() {
        out.warnings.push(format!(
            "Variables de la instancia ({}): SET GLOBAL las cambia solo en el TiDB de esta \
             conexión y hasta que se reinicie; para conservarlas, copialas a la sección \
             [instance] de su archivo de configuración.",
            names(&instance)
        ));
    }
    for e in extensions {
        out.warnings.push(format!(
            "«{}»: TiDB no instala extensiones con SQL: quedó afuera.",
            e.name
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::change;
    use super::*;

    #[test]
    fn reads_tidb_version() {
        let text = "Release Version: v8.5.3\nEdition: Community\nGit Commit Hash: dc25";
        assert_eq!(
            version_lines(text),
            (Some("v8.5.3".into()), Some("Community".into()))
        );
    }

    #[test]
    fn variables_and_config_script() {
        let settings = [
            change("tidb_mem_quota_query", Some("2147483648"), Some(false)),
            change("tidb_txn_mode", Some("optimistic"), Some(false)),
            change("tidb_gc_life_time", None, Some(false)),
            change("tidb_slow_log_threshold", Some("500"), Some(false)),
            change("tikv.raftstore.raft-log-gc-threshold", Some("100"), None),
            change("tikv.storage.block-cache.capacity", Some("1GiB"), None),
            change("pd.schedule.leader-schedule-limit", None, None),
            change("tidb.log.level", Some("warn"), Some(true)),
        ];
        let refs: Vec<&SettingChange> = settings.iter().collect();
        let mut s = SyncScript::default();
        script(&refs, &[], &mut s);
        assert_eq!(
            s.statements,
            vec![
                "SET GLOBAL tidb_mem_quota_query = 2147483648",
                "SET GLOBAL tidb_txn_mode = 'optimistic'",
                "SET GLOBAL tidb_gc_life_time = DEFAULT",
                "SET GLOBAL tidb_slow_log_threshold = 500",
                "SET CONFIG tikv `raftstore.raft-log-gc-threshold` = 100",
                "SET CONFIG tikv `storage.block-cache.capacity` = '1GiB'",
            ]
        );
        let w = s.warnings.join("\n");
        assert!(w.contains("«pd.schedule.leader-schedule-limit»: SET CONFIG no vuelve"));
        assert!(w.contains("tidb.toml") && w.contains("tidb.log.level"));
        assert!(w.contains("Variables de la instancia (tidb_slow_log_threshold)"));
        assert!(w.contains("tiup cluster edit-config"));
    }
}
