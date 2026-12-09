//! Db2's configuration: LUW (`DBMCFG`, `DBCFG`, the profile registry), for
//! i (system values) and for z/OS (subsystem parameters).

use super::{cell, has_any, kind_of, lit, pick, plain, Reader, Warn};
use crate::monitor::Set;
use dbine_driver::settings::{
    Extension, Setting, SettingsChanges, EXTENSION_INSTALL, EXTENSION_REMOVE, EXTENSION_UPDATE,
    SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::{Result, SyncScript};

// ------------------------------------------------------------------ LUW

const CAT_DBM: &str = "Database manager (DBM CFG)";
const CAT_DB: &str = "Database (DB CFG)";
const CAT_REGISTRY: &str = "Registry (db2set)";

/// Reported only: informational parameters and the database's state.
const READ_ONLY: &[&str] = &[
    "nodetype",
    "release",
    "diagpath_resolved",
    "cf_diagpath_resolved",
    "cur_eff_arch_lvl",
    "cur_eff_code_lvl",
    "backup_pending",
    "codepage",
    "codeset",
    "collate_info",
    "country",
    "territory",
    "database_consistent",
    "database_level",
    "db_collname",
    "hadr_db_role",
    "log_retain_status",
    "user_exit_status",
    "loghead",
    "logpath",
    "multipage_alloc",
    "numsegs",
    "pagesize",
    "restore_pending",
    "rollfwd_pending",
    "upgrade_pending",
    "encrypted_database",
    "db_seed",
    "db_update_lvl_state",
    "suspend_io",
    "restrict_access",
    "number_compat",
    "varchar2_compat",
    "date_compat",
];

/// Paths, ports, names and measures of this host.
const HOST_SPECIFIC: &[&str] = &[
    "dftdbpath",
    "diagpath",
    "diagpath_resolved",
    "alt_diagpath",
    "cf_diagpath",
    "cf_diagpath_resolved",
    "jdk_path",
    "python_path",
    "r_path",
    "spm_name",
    "spm_log_path",
    "svcename",
    "ssl_svcename",
    "ssl_svr_keydb",
    "ssl_svr_stash",
    "ssl_clnt_keydb",
    "ssl_clnt_stash",
    "keystore_location",
    "cpuspeed",
    "comm_bandwidth",
    "logpath",
    "newlogpath",
    "mirrorlogpath",
    "overflowlogpath",
    "failarchpath",
    "logarchmeth1",
    "logarchmeth2",
    "loghead",
    "hadr_local_host",
    "hadr_local_svc",
    "hadr_remote_host",
    "hadr_remote_svc",
    "hadr_remote_inst",
    "hadr_target_list",
    "extbl_location",
    "ctrl_file_recov_path",
    "tsm_nodename",
    "db_seed",
];

/// Values that may hold a password or a vendor's credentials.
const SECRETS: &[&str] = &["tsm_password", "logarchopt1", "logarchopt2", "vendoropt"];

/// The unit of a parameter's value, as Db2's documentation gives it (4 KB
/// pages for most memory sizes).
fn unit(name: &str) -> Option<&'static str> {
    Some(match name {
        "agent_stack_sz" | "aslheapsz" | "audit_buf_sz" | "instance_memory" | "java_heap_sz"
        | "sys_java_heap_sz" | "mon_heap_sz" | "sheapthres" | "cf_mem_sz" | "app_ctl_heap_sz"
        | "appgroup_mem_sz" | "applheapsz" | "appl_memory" | "catalogcache_sz"
        | "database_memory" | "dbheap" | "locklist" | "logbufsz" | "logfilsiz" | "pckcachesz"
        | "sheapthres_shr" | "sortheap" | "stat_heap_sz" | "stmtheap" | "util_heap_sz"
        | "cf_db_mem_sz" | "cf_gbp_sz" | "cf_lock_sz" | "cf_sca_sz" | "hadr_spool_limit" => "4kB",
        "rqrioblk" | "pagesize" | "fcm_buffer_size" => "B",
        "diagsize" | "multipartsizemb" | "log_disk_cap" => "MB",
        "dlchktime" => "ms",
        "mon_lw_thresh" => "us",
        "conn_elapse" | "resync_interval" | "archretrydelay" | "locktimeout" | "hadr_timeout"
        | "hadr_peer_window" | "hadr_replay_delay" | "page_age_trgt_mcr" | "page_age_trgt_gcr" => {
            "s"
        }
        "start_stop_time" | "max_time_diff" | "wlm_collect_int" | "authn_cache_duration" => "min",
        "rec_his_retentn" => "d",
        _ => return None,
    })
}

/// The value as the comparison takes it: `AUTOMATIC` when Db2 tunes it,
/// without the state Db2 appends (`ON (Active)` is `ON`).
fn shown(value: Option<&str>, flags: Option<&str>) -> Option<String> {
    if flags.is_some_and(|f| f.eq_ignore_ascii_case("AUTOMATIC")) {
        return Some("AUTOMATIC".into());
    }
    let v = value?.trim();
    let v = match v.find(" (") {
        Some(i) if v.ends_with(')') => &v[..i],
        _ => v,
    };
    Some(v.to_string())
}

/// The contract's kind from `DATATYPE` and the value.
fn kind(datatype: Option<&str>, value: Option<&str>) -> Option<String> {
    let v = value?;
    if v == "AUTOMATIC" {
        return None;
    }
    let k = kind_of(v)?;
    let t = datatype.unwrap_or("").to_ascii_uppercase();
    Some(if k == "bool" {
        "bool".into()
    } else if t.starts_with("VARCHAR") || t.starts_with("CHAR") {
        "string".into()
    } else {
        k
    })
}

/// One row of `DBMCFG` or `DBCFG`.
fn cfg_row(s: &Set, i: usize, scope: &str, category: &str) -> Option<(Setting, bool)> {
    let name = s.get(i, "NAME")?.to_ascii_lowercase();
    let flags = s.get(i, "VALUE_FLAGS");
    let dflags = s.get(i, "DEFERRED_VALUE_FLAGS").or(flags);
    let value = shown(s.get(i, "VALUE"), flags);
    let deferred = shown(s.get(i, "DEFERRED_VALUE"), dflags);
    let computed = flags.is_some_and(|f| f.eq_ignore_ascii_case("COMPUTED"));
    let secret = SECRETS.contains(&name.as_str());
    Some((
        Setting {
            scope: scope.into(),
            category: Some(category.into()),
            kind: kind(s.get(i, "DATATYPE"), value.as_deref()),
            unit: unit(&name).map(str::to_string),
            source: flags
                .filter(|f| {
                    f.eq_ignore_ascii_case("AUTOMATIC") || f.eq_ignore_ascii_case("COMPUTED")
                })
                .map(str::to_string),
            pending_restart: !computed && deferred != value,
            read_only: READ_ONLY.contains(&name.as_str()),
            host_specific: HOST_SPECIFIC.contains(&name.as_str()),
            ..Setting::server(name, value)
        },
        secret,
    ))
}

pub(super) fn read_luw(r: &mut Reader, database: Option<&str>) -> Result<()> {
    if let Some(s) = r.q_quiet("SELECT SERVICE_LEVEL FROM SYSIBMADM.ENV_INST_INFO", &[])? {
        if let Some(v) = s.text("SERVICE_LEVEL") {
            r.out.version = luw_version(&v);
        }
    }
    if let Some(s) = r.q_quiet(
        "SELECT INSTALLED_PROD_FULLNAME, LICENSE_TYPE FROM SYSIBMADM.ENV_PROD_INFO WHERE LICENSE_INSTALLED = 'Y'",
        &[],
    )? {
        r.out.edition = s
            .text("INSTALLED_PROD_FULLNAME")
            .map(|e| edition(&e, s.get(0, "LICENSE_TYPE")));
    }
    if let Some(s) = r.q(
        "la configuración de la instancia (SYSIBMADM.DBMCFG)",
        "SELECT NAME, VALUE, VALUE_FLAGS, DEFERRED_VALUE, DEFERRED_VALUE_FLAGS, DATATYPE FROM SYSIBMADM.DBMCFG ORDER BY NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            if let Some((st, secret)) = cfg_row(&s, i, SCOPE_SERVER, CAT_DBM) {
                r.push(st, secret);
            }
        }
    }
    if let Some(s) = r.q(
        "el registro de Db2 (SYSIBMADM.REG_VARIABLES)",
        "SELECT REG_VAR_NAME, REG_VAR_VALUE, LEVEL FROM SYSIBMADM.REG_VARIABLES ORDER BY REG_VAR_NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "REG_VAR_NAME") else {
                continue;
            };
            let level = s.get(i, "LEVEL").unwrap_or("");
            let value = cell(&s, i, "REG_VAR_VALUE");
            let st = Setting {
                category: Some(CAT_REGISTRY.into()),
                kind: value.as_deref().and_then(kind_of),
                source: registry_level(level).map(str::to_string),
                restart: Some(true),
                host_specific: level == "E"
                    || has_any(&name, &["path", "instprof", "db2system", "db2instance", "db2nodeexclude"]),
                ..Setting::server(name.clone(), value)
            };
            let secret = super::secret_name(&name);
            r.push(st, secret);
        }
    }
    if let Some(s) = r.q_quiet(
        "SELECT FEATURE_NAME, FEATURE_FULLNAME, LICENSE_INSTALLED, FEATURE_USE_STATUS FROM SYSIBMADM.ENV_FEATURE_INFO",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "FEATURE_NAME") else {
                continue;
            };
            r.out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: None,
                kind: "feature".into(),
                status: cell(&s, i, "FEATURE_USE_STATUS").or_else(|| cell(&s, i, "LICENSE_INSTALLED")),
            });
        }
    }
    if database.is_none() {
        return Ok(());
    }
    if let Some(s) = r.q(
        "la configuración de la base (SYSIBMADM.DBCFG)",
        "SELECT NAME, VALUE, VALUE_FLAGS, DEFERRED_VALUE, DEFERRED_VALUE_FLAGS, DATATYPE FROM SYSIBMADM.DBCFG ORDER BY NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            if let Some((st, secret)) = cfg_row(&s, i, SCOPE_DATABASE, CAT_DB) {
                r.push(st, secret);
            }
        }
    }
    if let Some(s) = r.q(
        "los wrappers de federación (SYSCAT.WRAPPERS)",
        "SELECT WRAPNAME, LIBRARY FROM SYSCAT.WRAPPERS ORDER BY WRAPNAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "WRAPNAME") else {
                continue;
            };
            r.out.extensions.push(Extension {
                scope: SCOPE_DATABASE.into(),
                name,
                version: None,
                kind: "wrapper".into(),
                status: None,
            });
        }
    }
    Ok(())
}

/// `DB2 v12.1.5.0` → `12.1.5.0`.
fn luw_version(service_level: &str) -> String {
    let v = service_level.trim();
    let lower = v.to_ascii_lowercase();
    match lower.find(" v") {
        Some(i) => v[i + 2..].trim().to_string(),
        None => v.to_string(),
    }
}

/// `DB2_DEVELOPER_C_EDITION` and `COMMUNITY` → `DB2 DEVELOPER C EDITION
/// (COMMUNITY)`.
fn edition(product: &str, license: Option<&str>) -> String {
    let p = product.replace('_', " ");
    match license.filter(|l| !l.is_empty() && *l != "-") {
        Some(l) => format!("{p} ({l})"),
        None => p,
    }
}

fn registry_level(level: &str) -> Option<&'static str> {
    Some(match level {
        "I" => "instance profile",
        "G" => "global profile",
        "N" => "member profile",
        "E" => "environment",
        _ => return None,
    })
}

/// A registry variable (`DB2COMM`, `DB2_COMPATIBILITY_VECTOR`): the
/// configuration parameters are lower case and never start with `db2`.
fn registry(name: &str) -> bool {
    name.starts_with("DB2")
}

/// A registry variable's name as `db2set` takes it: upper-case letters,
/// digits and `_`.
fn registry_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// `v` as one word of a POSIX shell: as it is when no shell reads any of
/// its characters specially, otherwise in single quotes (a `'` written as
/// `'\''`). The values come from another server or a snapshot, and the user
/// may paste the `db2set` commands into a terminal.
fn sh_quote(v: &str) -> String {
    if !v.is_empty()
        && v.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '@' | '+' | ':' | ',' | '.' | '/' | '_' | '-')
        })
    {
        return v.to_string();
    }
    format!("'{}'", v.replace('\'', r"'\''"))
}

/// A value for `UPDATE … CFG USING`: double quotes around one with blanks.
fn cfg_value(v: &str) -> String {
    let v = shown(Some(v), None).unwrap_or_default();
    if v.is_empty() || v.chars().any(char::is_whitespace) {
        format!("\"{}\"", v.replace('"', ""))
    } else {
        v
    }
}

/// `CALL SYSPROC.ADMIN_CMD('…')`.
fn admin_cmd(cmd: &str) -> String {
    format!("CALL SYSPROC.ADMIN_CMD({})", lit(cmd))
}

pub(super) fn script_luw(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    let mut regs = Vec::new();
    let mut cfg = false;
    for c in &changes.settings {
        if !plain(&c.name, &[]) {
            w.bad_name(c);
            continue;
        }
        if registry(&c.name) {
            // The name goes into a command line: it is never quoted.
            if !registry_name(&c.name) {
                w.bad_name(c);
                continue;
            }
            regs.push(match &c.value {
                Some(v) => format!("db2set {}={}", c.name, sh_quote(v)),
                None => format!("db2set {}=", c.name),
            });
            continue;
        }
        let name = c.name.to_ascii_lowercase();
        if READ_ONLY.contains(&name.as_str()) {
            w.read_only(c);
            continue;
        }
        let Some(value) = &c.value else {
            w.no_default(c, "Db2");
            continue;
        };
        let target = match c.scope.as_str() {
            SCOPE_SERVER => "DBM CFG".to_string(),
            SCOPE_DATABASE => match changes.database.as_deref().map(str::trim) {
                Some(db) if plain(db, &['@', '#', '$']) => format!("DB CFG FOR {db}"),
                Some(db) if !db.is_empty() => {
                    w.push(format!(
                        "«{db}» no es un nombre de base de Db2 válido: «{}» quedó afuera.",
                        c.name
                    ));
                    continue;
                }
                _ => {
                    w.no_database(c);
                    continue;
                }
            },
            _ => {
                w.bad_scope(c);
                continue;
            }
        };
        w.stmt(admin_cmd(&format!(
            "UPDATE {target} USING {name} {}",
            cfg_value(value)
        )));
        w.restart_if(c);
        cfg = true;
    }
    if cfg {
        w.push(
            "Db2 aplica en el momento los parámetros que se pueden cambiar en línea; los demás quedan diferidos \
             (DEFERRED_VALUE) hasta reiniciar la instancia (DBM CFG) o desactivar y activar la base (DB CFG).",
        );
    }
    if !regs.is_empty() {
        w.push(format!(
            "Las variables del registro de Db2 no se cambian por SQL: corré en el servidor, como el dueño de la \
             instancia, {} y reiniciá la instancia (db2stop / db2start).",
            regs.join("; ")
        ));
    }
    for e in &changes.extensions {
        if e.kind != "wrapper" {
            w.push(format!(
                "«{}» es una función o licencia de Db2 (db2licm): quedó afuera.",
                e.name
            ));
            continue;
        }
        if !plain(&e.name, &[]) {
            w.push(format!(
                "«{}» no es un nombre de wrapper válido: quedó afuera.",
                e.name
            ));
            continue;
        }
        match e.action.as_str() {
            EXTENSION_INSTALL => w.stmt(format!("CREATE WRAPPER {}", e.name)),
            EXTENSION_REMOVE => {
                w.stmt(format!("DROP WRAPPER {}", e.name));
                w.push(format!(
                    "DROP WRAPPER {} falla mientras haya servidores federados que lo usen.",
                    e.name
                ));
            }
            EXTENSION_UPDATE => w.push(format!(
                "El wrapper «{}» no tiene versión: quedó afuera.",
                e.name
            )),
            other => w.push(format!(
                "Extensión «{}»: acción «{other}» desconocida: quedó afuera.",
                e.name
            )),
        }
    }
    if changes
        .extensions
        .iter()
        .any(|e| e.kind == "wrapper" && e.action == EXTENSION_INSTALL)
    {
        w.push(
            "CREATE WRAPPER usa la biblioteca por omisión del wrapper: con otra, agregale LIBRARY '…'; la instancia \
             necesita FEDERATED = YES.",
        );
    }
    w.finish();
}

// ------------------------------------------------------------------ for i

/// Reported only: the machine's model and the IPL's state.
const I_READ_ONLY: &[&str] = &[
    "QABNORMSW",
    "QIPLSTS",
    "QMODEL",
    "QPRCFEAT",
    "QSRLNBR",
    "QDAYOFWEEK",
];

/// The clock and the machine's own identity.
const I_HOST: &[&str] = &[
    "QDATE",
    "QDATETIME",
    "QDAY",
    "QMONTH",
    "QYEAR",
    "QCENTURY",
    "QTIME",
    "QHOUR",
    "QMINUTE",
    "QSECOND",
    "QDAYOFWEEK",
    "QSRLNBR",
    "QMODEL",
    "QPRCFEAT",
    "QABNORMSW",
    "QIPLSTS",
];

pub(super) fn read_i(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet(
        "SELECT OS_VERSION, OS_RELEASE FROM SYSIBMADM.ENV_SYS_INFO",
        &[],
    )? {
        if let (Some(v), Some(rel)) = (s.text("OS_VERSION"), s.text("OS_RELEASE")) {
            r.out.version = format!("{v}.{rel}");
            r.out.edition = Some("IBM i".into());
        }
    }
    if let Some(s) = r.q(
        "los valores del sistema (QSYS2.SYSTEM_VALUE_INFO)",
        "SELECT SYSTEM_VALUE_NAME, CURRENT_NUMERIC_VALUE, CURRENT_CHARACTER_VALUE FROM QSYS2.SYSTEM_VALUE_INFO \
         ORDER BY SYSTEM_VALUE_NAME",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "SYSTEM_VALUE_NAME") else {
                continue;
            };
            let numeric = cell(&s, i, "CURRENT_NUMERIC_VALUE");
            let value = numeric.clone().or_else(|| cell(&s, i, "CURRENT_CHARACTER_VALUE"));
            let st = Setting {
                kind: match (&numeric, &value) {
                    (Some(n), _) => kind_of(n).filter(|k| k != "bool"),
                    (None, Some(_)) => Some("string".into()),
                    _ => None,
                },
                read_only: I_READ_ONLY.contains(&name.as_str()),
                host_specific: I_HOST.contains(&name.as_str()),
                ..Setting::server(name, value)
            };
            r.push(st, false);
        }
    }
    if let Some(s) = r.q(
        "los productos instalados (QSYS2.SOFTWARE_PRODUCT_INFO)",
        "SELECT PRODUCT_ID, PRODUCT_OPTION, RELEASE_LEVEL, LOAD_STATE FROM QSYS2.SOFTWARE_PRODUCT_INFO \
         WHERE INSTALLED = 'YES' AND LOAD_TYPE = 'CODE' ORDER BY PRODUCT_ID, PRODUCT_OPTION",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(id) = s.get(i, "PRODUCT_ID") else {
                continue;
            };
            r.out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name: format!("{id} {}", s.get(i, "PRODUCT_OPTION").unwrap_or("0000")),
                version: cell(&s, i, "RELEASE_LEVEL"),
                kind: "product".into(),
                status: cell(&s, i, "LOAD_STATE"),
            });
        }
    }
    if let Some(s) = r.q_quiet(
        "SELECT PTF_GROUP_NAME, PTF_GROUP_LEVEL, PTF_GROUP_STATUS FROM QSYS2.GROUP_PTF_INFO \
         WHERE PTF_GROUP_STATUS = 'INSTALLED' ORDER BY PTF_GROUP_NAME, PTF_GROUP_LEVEL DESC",
        &[],
    )? {
        for i in 0..s.rows.len() {
            let Some(name) = cell(&s, i, "PTF_GROUP_NAME") else {
                continue;
            };
            if r.out
                .extensions
                .iter()
                .any(|e| e.kind == "PTF group" && e.name == name)
            {
                continue;
            }
            r.out.extensions.push(Extension {
                scope: SCOPE_SERVER.into(),
                name,
                version: cell(&s, i, "PTF_GROUP_LEVEL"),
                kind: "PTF group".into(),
                status: cell(&s, i, "PTF_GROUP_STATUS"),
            });
        }
    }
    Ok(())
}

/// A system value's name: `Q` and letters or digits.
fn sysval_name(name: &str) -> bool {
    name.starts_with('Q')
        && name.len() <= 10
        && plain(name, &[])
        && name == name.to_ascii_uppercase()
}

pub(super) fn script_i(changes: &SettingsChanges, out: &mut SyncScript) {
    let mut w = Warn::new(out);
    for c in super::server_changes(changes, &mut w) {
        if !sysval_name(&c.name) {
            w.bad_name(c);
            continue;
        }
        if I_READ_ONLY.contains(&c.name.as_str()) {
            w.read_only(c);
            continue;
        }
        let Some(value) = &c.value else {
            w.no_default(c, "IBM i");
            continue;
        };
        let cmd = format!("CHGSYSVAL SYSVAL({}) VALUE({})", c.name, lit(value));
        w.stmt(format!("CALL QSYS2.QCMDEXC({})", lit(&cmd)));
        w.restart_if(c);
    }
    if !w.out.statements.is_empty() {
        w.push(
            "CHGSYSVAL necesita autoridad especial *ALLOBJ (y *SECADM para los valores de seguridad); algunos valores \
             toman efecto recién en los trabajos nuevos o en el próximo IPL.",
        );
    }
    w.extensions_left(
        &changes.extensions,
        "Los productos y grupos de PTF se instalan con RSTLICPGM e INSPTF (o PTF Group Management), no por SQL",
    );
    w.finish();
}

// ------------------------------------------------------------------ z/OS

/// Subsystem parameters naming this subsystem's network identity or its
/// data sets.
fn zos_host(name: &str) -> bool {
    matches!(
        name,
        "PORT"
            | "SECPORT"
            | "RESPORT"
            | "IPNAME"
            | "IPV4"
            | "IPV6"
            | "LUNAME"
            | "LOCATION"
            | "SSID"
            | "ARCPFX1"
            | "ARCPFX2"
            | "CATALOG"
    ) || has_any(name, &["pfx", "hlq", "dsn"])
}

pub(super) fn read_zos(r: &mut Reader) -> Result<()> {
    if let Some(s) = r.q_quiet(
        "SELECT GETVARIABLE('SYSIBM.VERSION') AS V FROM SYSIBM.SYSDUMMY1",
        &[],
    )? {
        if let Some(v) = s.text("V") {
            r.out.version = v;
        }
    }
    if let Some(s) = r.q_quiet(
        "SELECT FUNCTION_LVL FROM SYSIBM.SYSLEVELUPDATES ORDER BY EFFECTIVE_TIME DESC FETCH FIRST 1 ROW ONLY",
        &[],
    )? {
        if let Some(fl) = s.text("FUNCTION_LVL") {
            r.out.version = format!("{} ({fl})", r.out.version).trim().to_string();
        }
    }
    r.out.edition = Some("Db2 for z/OS".into());
    let Some((s, outs)) = r.call(
        "los parámetros del subsistema (SYSPROC.ADMIN_INFO_SYSPARM)",
        "CALL SYSPROC.ADMIN_INFO_SYSPARM(?, ?, ?)",
        &[None],
        2,
    )?
    else {
        return Ok(());
    };
    let rc = outs.first().cloned().flatten().unwrap_or_default();
    if !rc.trim().is_empty() && rc.trim() != "0" {
        let msg = outs.get(1).cloned().flatten().unwrap_or_default();
        r.note(format!(
            "SYSPROC.ADMIN_INFO_SYSPARM respondió el código {}: {}",
            rc.trim(),
            msg.trim()
        ));
    }
    for i in 0..s.rows.len() {
        let Some(name) = pick(&s, i, &["PARAMETER", "PARAMETER_NAME", "NAME"]).map(str::to_string)
        else {
            continue;
        };
        let value = pick(&s, i, &["VALUE", "PARAMETER_VALUE"]).map(str::to_string);
        let st = Setting {
            category: pick(&s, i, &["MACRO"]).map(str::to_string),
            description: pick(&s, i, &["INSTALL_FIELD", "INSTFIELD", "DESCRIPTION"])
                .map(str::to_string),
            kind: value.as_deref().and_then(kind_of),
            source: Some("DSNZPARM".into()),
            host_specific: zos_host(&name),
            ..Setting::server(name.clone(), value)
        };
        r.push(st, super::secret_name(&name));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use crate::settings::Reader;
    use dbine_driver::settings::SettingsChanges;

    #[test]
    fn luw_reads_instance_database_and_registry() {
        let cfg_cols = &[
            "NAME",
            "VALUE",
            "VALUE_FLAGS",
            "DEFERRED_VALUE",
            "DEFERRED_VALUE_FLAGS",
            "DATATYPE",
        ];
        let mut c = Canned {
            replies: vec![
                (
                    "ENV_INST_INFO",
                    set(&["SERVICE_LEVEL"], vec![vec![Some("DB2 v12.1.5.0")]]),
                ),
                (
                    "ENV_PROD_INFO",
                    set(
                        &["INSTALLED_PROD_FULLNAME", "LICENSE_TYPE"],
                        vec![vec![Some("DB2_DEVELOPER_C_EDITION"), Some("COMMUNITY")]],
                    ),
                ),
                (
                    "DBMCFG",
                    set(
                        cfg_cols,
                        vec![
                            vec![
                                Some("instance_memory"),
                                Some("2097152"),
                                Some("AUTOMATIC"),
                                Some("2097152"),
                                Some("AUTOMATIC"),
                                Some("BIGINT"),
                            ],
                            vec![
                                Some("svcename"),
                                Some("db2c_db2inst1"),
                                Some("NONE"),
                                Some("db2c_db2inst1"),
                                Some("NONE"),
                                Some("VARCHAR(14)"),
                            ],
                            vec![
                                Some("intra_parallel"),
                                Some("NO"),
                                Some("NONE"),
                                Some("YES"),
                                Some("NONE"),
                                Some("VARCHAR(3)"),
                            ],
                            vec![
                                Some("wlm_disp_concur"),
                                Some("16"),
                                Some("COMPUTED"),
                                Some("-1"),
                                Some("COMPUTED"),
                                Some("INTEGER"),
                            ],
                            vec![
                                Some("release"),
                                Some("0x1600"),
                                Some("NONE"),
                                Some("0x1600"),
                                Some("NONE"),
                                Some("INTEGER"),
                            ],
                            vec![
                                Some("comm_bandwidth"),
                                Some("1.000000e+02"),
                                Some("NONE"),
                                Some("1.000000e+02"),
                                Some("NONE"),
                                Some("REAL"),
                            ],
                        ],
                    ),
                ),
                (
                    "REG_VARIABLES",
                    set(
                        &["REG_VAR_NAME", "REG_VAR_VALUE", "LEVEL"],
                        vec![
                            vec![Some("DB2COMM"), Some("TCPIP"), Some("I")],
                            vec![Some("DB2SYSTEM"), Some("f28d44bd1cb7"), Some("G")],
                        ],
                    ),
                ),
                (
                    "DBCFG",
                    set(
                        cfg_cols,
                        vec![
                            vec![
                                Some("dft_queryopt"),
                                Some("5"),
                                Some("NONE"),
                                Some("5"),
                                Some("NONE"),
                                Some("BIGINT"),
                            ],
                            vec![
                                Some("self_tuning_mem"),
                                Some("ON (Active)"),
                                Some("NONE"),
                                Some("ON"),
                                Some("NONE"),
                                Some("VARCHAR(3)"),
                            ],
                            vec![
                                Some("tsm_password"),
                                Some("s3cr3t"),
                                Some("NONE"),
                                Some("s3cr3t"),
                                Some("NONE"),
                                Some("VARCHAR(64)"),
                            ],
                            vec![
                                Some("locklist"),
                                Some("4096"),
                                Some("AUTOMATIC"),
                                Some("4096"),
                                Some("AUTOMATIC"),
                                Some("BIGINT"),
                            ],
                            vec![
                                Some("codepage"),
                                Some("1208"),
                                Some("NONE"),
                                Some("1208"),
                                Some("NONE"),
                                Some("INTEGER"),
                            ],
                        ],
                    ),
                ),
                (
                    "SYSCAT.WRAPPERS",
                    set(
                        &["WRAPNAME", "LIBRARY"],
                        vec![vec![Some("DRDA"), Some("libdb2drda.so")]],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read_luw(&mut r, Some("TESTDB")).unwrap();
        let got = r.out;
        assert_eq!(got.version, "12.1.5.0");
        assert_eq!(
            got.edition.as_deref(),
            Some("DB2 DEVELOPER C EDITION (COMMUNITY)")
        );
        let mem = find(&got, SCOPE_SERVER, "instance_memory");
        assert_eq!(mem.value.as_deref(), Some("AUTOMATIC"));
        assert_eq!(mem.unit.as_deref(), Some("4kB"));
        assert_eq!(mem.kind, None);
        assert!(!mem.pending_restart);
        assert!(find(&got, SCOPE_SERVER, "svcename").host_specific);
        let ip = find(&got, SCOPE_SERVER, "intra_parallel");
        assert_eq!(ip.kind.as_deref(), Some("bool"));
        assert!(ip.pending_restart);
        assert!(!find(&got, SCOPE_SERVER, "wlm_disp_concur").pending_restart);
        assert!(find(&got, SCOPE_SERVER, "release").read_only);
        assert_eq!(
            find(&got, SCOPE_SERVER, "comm_bandwidth").kind.as_deref(),
            Some("real")
        );
        let comm = find(&got, SCOPE_SERVER, "DB2COMM");
        assert_eq!(comm.restart, Some(true));
        assert_eq!(comm.source.as_deref(), Some("instance profile"));
        assert!(find(&got, SCOPE_SERVER, "DB2SYSTEM").host_specific);
        let q = find(&got, SCOPE_DATABASE, "dft_queryopt");
        assert_eq!(q.kind.as_deref(), Some("integer"));
        let stm = find(&got, SCOPE_DATABASE, "self_tuning_mem");
        assert_eq!(stm.value.as_deref(), Some("ON"));
        assert!(!stm.pending_restart);
        let pw = find(&got, SCOPE_DATABASE, "tsm_password");
        assert_eq!(pw.value, None);
        assert_eq!(pw.hash.as_deref().map(str::len), Some(64));
        assert!(find(&got, SCOPE_DATABASE, "codepage").read_only);
        assert!(got
            .extensions
            .iter()
            .any(|e| e.name == "DRDA" && e.kind == "wrapper"));
        // ENV_FEATURE_INFO is optional: no note for it.
        assert!(got.notes.is_empty(), "{:?}", got.notes);
    }

    #[test]
    fn luw_without_database_skips_dbcfg() {
        let mut c = Canned::default();
        let notes = {
            let mut r = Reader::new(&mut c);
            read_luw(&mut r, None).unwrap();
            r.out.notes
        };
        assert!(!c.seen.iter().any(|s| s.contains("DBCFG")));
        // DBMCFG and the registry refused: two notes.
        assert_eq!(notes.len(), 2, "{notes:?}");
    }

    #[test]
    fn luw_script() {
        let mut out = SyncScript::default();
        script_luw(
            &SettingsChanges {
                database: Some("TESTDB".into()),
                settings: vec![
                    change(SCOPE_SERVER, "dft_mon_lock", Some("ON"), Some(false)),
                    change(SCOPE_SERVER, "svcename", Some("db2c_db2inst1"), Some(true)),
                    change(SCOPE_DATABASE, "dft_queryopt", Some("3"), None),
                    change(SCOPE_DATABASE, "locklist", Some("AUTOMATIC"), None),
                    change(SCOPE_DATABASE, "self_tuning_mem", Some("ON (Active)"), None),
                    change(SCOPE_DATABASE, "logarchmeth1", Some("DISK:/db logs/"), None),
                    change(SCOPE_DATABASE, "codepage", Some("819"), None),
                    change(SCOPE_DATABASE, "sortheap", None, None),
                    change(SCOPE_SERVER, "DB2COMM", Some("TCPIP,SSL"), Some(true)),
                    change(SCOPE_SERVER, "x'); DROP", Some("1"), None),
                ],
                extensions: vec![
                    ext("DRDA", None, EXTENSION_INSTALL, "wrapper"),
                    ext("ODBC", None, EXTENSION_REMOVE, "wrapper"),
                ],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "CALL SYSPROC.ADMIN_CMD('UPDATE DBM CFG USING dft_mon_lock ON')",
                "CALL SYSPROC.ADMIN_CMD('UPDATE DBM CFG USING svcename db2c_db2inst1')",
                "CALL SYSPROC.ADMIN_CMD('UPDATE DB CFG FOR TESTDB USING dft_queryopt 3')",
                "CALL SYSPROC.ADMIN_CMD('UPDATE DB CFG FOR TESTDB USING locklist AUTOMATIC')",
                "CALL SYSPROC.ADMIN_CMD('UPDATE DB CFG FOR TESTDB USING self_tuning_mem ON')",
                "CALL SYSPROC.ADMIN_CMD('UPDATE DB CFG FOR TESTDB USING logarchmeth1 \"DISK:/db logs/\"')",
                "CREATE WRAPPER DRDA",
                "DROP WRAPPER ODBC",
            ]
        );
        let all = out.warnings.join("\n");
        assert!(all.contains("«codepage» no se puede cambiar"), "{all}");
        assert!(all.contains("«sortheap»"), "{all}");
        assert!(all.contains("db2set DB2COMM=TCPIP,SSL"), "{all}");
        assert!(all.contains("no es un nombre de parámetro válido"), "{all}");
        assert!(
            all.contains("reiniciar el servidor para tomar efecto: svcename"),
            "{all}"
        );
    }

    #[test]
    fn luw_registry_commands_are_safe_to_paste() {
        let mut out = SyncScript::default();
        script_luw(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(
                        SCOPE_SERVER,
                        "DB2COMM",
                        Some("x'; touch /tmp/p; echo '"),
                        None,
                    ),
                    change(
                        SCOPE_SERVER,
                        "DB2_COMPATIBILITY_VECTOR",
                        Some("$(id)"),
                        None,
                    ),
                    change(SCOPE_SERVER, "DB2AUTOSTART", Some("YES"), None),
                    change(SCOPE_SERVER, "DB2envlist", Some("1"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert!(out.statements.is_empty(), "{:?}", out.statements);
        let all = out.warnings.join("\n");
        assert!(
            all.contains(
                "db2set DB2COMM='x'\\''; touch /tmp/p; echo '\\'''; \
                 db2set DB2_COMPATIBILITY_VECTOR='$(id)'; db2set DB2AUTOSTART=YES "
            ),
            "{all}"
        );
        assert!(
            all.contains("«DB2envlist» no es un nombre de parámetro válido: quedó afuera."),
            "{all}"
        );
        assert!(!all.contains("db2set DB2envlist"), "{all}");
    }

    #[test]
    fn luw_database_settings_need_the_database() {
        let mut out = SyncScript::default();
        script_luw(
            &SettingsChanges {
                database: None,
                settings: vec![change(SCOPE_DATABASE, "dft_queryopt", Some("3"), None)],
                extensions: vec![],
            },
            &mut out,
        );
        assert!(out.statements.is_empty());
        assert!(out.warnings[0].contains("no se indicó cuál"));
    }

    #[test]
    fn i_reads_system_values_and_products() {
        let mut c = Canned {
            replies: vec![
                (
                    "ENV_SYS_INFO",
                    set(
                        &["OS_VERSION", "OS_RELEASE"],
                        vec![vec![Some("7"), Some("5")]],
                    ),
                ),
                (
                    "SYSTEM_VALUE_INFO",
                    set(
                        &[
                            "SYSTEM_VALUE_NAME",
                            "CURRENT_NUMERIC_VALUE",
                            "CURRENT_CHARACTER_VALUE",
                        ],
                        vec![
                            vec![Some("QMAXSIGN"), None, Some("000005")],
                            vec![Some("QCCSID"), Some("65535"), None],
                            vec![Some("QSRLNBR"), None, Some("78ABC12")],
                        ],
                    ),
                ),
                (
                    "SOFTWARE_PRODUCT_INFO",
                    set(
                        &[
                            "PRODUCT_ID",
                            "PRODUCT_OPTION",
                            "RELEASE_LEVEL",
                            "LOAD_STATE",
                        ],
                        vec![vec![
                            Some("5770SS1"),
                            Some("0001"),
                            Some("V7R5M0"),
                            Some("90"),
                        ]],
                    ),
                ),
                (
                    "GROUP_PTF_INFO",
                    set(
                        &["PTF_GROUP_NAME", "PTF_GROUP_LEVEL", "PTF_GROUP_STATUS"],
                        vec![
                            vec![Some("SF99950"), Some("12"), Some("INSTALLED")],
                            vec![Some("SF99950"), Some("10"), Some("INSTALLED")],
                        ],
                    ),
                ),
            ],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read_i(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "7.5");
        assert_eq!(
            find(&got, SCOPE_SERVER, "QCCSID").kind.as_deref(),
            Some("integer")
        );
        assert_eq!(
            find(&got, SCOPE_SERVER, "QMAXSIGN").value.as_deref(),
            Some("000005")
        );
        let sn = find(&got, SCOPE_SERVER, "QSRLNBR");
        assert!(sn.read_only && sn.host_specific);
        assert!(got
            .extensions
            .iter()
            .any(|e| e.name == "5770SS1 0001" && e.version.as_deref() == Some("V7R5M0")));
        let ptf: Vec<_> = got
            .extensions
            .iter()
            .filter(|e| e.kind == "PTF group")
            .collect();
        assert_eq!(ptf.len(), 1);
        assert_eq!(ptf[0].version.as_deref(), Some("12"));
    }

    #[test]
    fn i_script() {
        let mut out = SyncScript::default();
        script_i(
            &SettingsChanges {
                database: None,
                settings: vec![
                    change(SCOPE_SERVER, "QMAXSIGN", Some("5"), None),
                    change(
                        SCOPE_SERVER,
                        "QSYSLIBL",
                        Some("QSYS QSYS2 QHLPSYS QUSRSYS"),
                        None,
                    ),
                    change(SCOPE_SERVER, "QMODEL", Some("X"), None),
                    change(SCOPE_SERVER, "qbad", Some("1"), None),
                ],
                extensions: vec![],
            },
            &mut out,
        );
        assert_eq!(
            out.statements,
            vec![
                "CALL QSYS2.QCMDEXC('CHGSYSVAL SYSVAL(QMAXSIGN) VALUE(''5'')')",
                "CALL QSYS2.QCMDEXC('CHGSYSVAL SYSVAL(QSYSLIBL) VALUE(''QSYS QSYS2 QHLPSYS QUSRSYS'')')",
            ]
        );
        assert!(out.warnings.iter().any(|w| w.contains("QMODEL")));
        assert!(out.warnings.iter().any(|w| w.contains("qbad")));
    }

    #[test]
    fn zos_reads_the_subsystem_parameters() {
        let mut c = Canned {
            replies: vec![("SYSIBM.VERSION", set(&["V"], vec![vec![Some("DSN13015")]]))],
            calls: vec![(
                "ADMIN_INFO_SYSPARM",
                set(
                    &["ROWNUM", "MACRO", "PARAMETER", "INSTALL_FIELD", "VALUE"],
                    vec![
                        vec![
                            Some("1"),
                            Some("DSN6SYSP"),
                            Some("CTHREAD"),
                            Some("MAX USERS"),
                            Some("200"),
                        ],
                        vec![
                            Some("2"),
                            Some("DSN6FAC"),
                            Some("PORT"),
                            Some("DRDA PORT"),
                            Some("446"),
                        ],
                    ],
                ),
                vec![Some("0".into()), None],
            )],
            ..Default::default()
        };
        let mut r = Reader::new(&mut c);
        read_zos(&mut r).unwrap();
        let got = r.out;
        assert_eq!(got.version, "DSN13015");
        let ct = find(&got, SCOPE_SERVER, "CTHREAD");
        assert_eq!(ct.category.as_deref(), Some("DSN6SYSP"));
        assert_eq!(ct.kind.as_deref(), Some("integer"));
        assert!(find(&got, SCOPE_SERVER, "PORT").host_specific);
    }

    #[test]
    fn helpers() {
        assert_eq!(luw_version("DB2 v11.5.9.0"), "11.5.9.0");
        assert_eq!(cfg_value("ON (Active)"), "ON");
        assert_eq!(cfg_value("a b"), "\"a b\"");
        assert!(registry("DB2_COMPATIBILITY_VECTOR"));
        assert!(!registry("dft_queryopt"));
        assert!(registry_name("DB2_COMPATIBILITY_VECTOR") && registry_name("DB2COMM"));
        assert!(!registry_name("DB2comm") && !registry_name("DB2 X") && !registry_name(""));
        assert_eq!(sh_quote("TCPIP,SSL"), "TCPIP,SSL");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("ORA"), "ORA");
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("a'b"), r"'a'\''b'");
        assert_eq!(unit("sortheap"), Some("4kB"));
    }
}
