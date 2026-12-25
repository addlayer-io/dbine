//! A local DuckDB database on disk, encrypted, on a DuckDB instance of its
//! own: what the results store (`results_store.rs`) and the data compare's
//! scratch tables (`commands/data_compare.rs`) are built on. What was
//! verified is in docs/results-store.md.
//!
//! The setup, in this order and checked before anything is written:
//! 1. [`configure`]: no extension loads or installs by itself
//!    ([`NO_EXTENSIONS`]); `httpfs` loaded (DuckDB writes encrypted files
//!    securely only with its OpenSSL), installed the first time from the
//!    repository set in Settings ([`EXTENSION_REPOSITORY_SETTING`], which
//!    every extension DBine installs itself comes from); temp files in the caller's folder and
//!    encrypted (`temp_file_encryption`: verified to leak plaintext without
//!    it); a memory limit.
//! 2. [`attach`]: the file, with `ENCRYPTION_KEY`, under the caller's alias.
//! 3. [`lock`]: `USE` that alias, no external access, configuration locked;
//!    then every setting is read back and the session is refused if one is
//!    off.
//!
//! The key never goes to a log or an error: [`redact`] takes it out of every
//! DuckDB error.

use crate::error::{CommandError, CommandResult};
use dbine_driver::{ConnectionConfig, QueryOutcome, Session};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// 256 bits from the OS generator, as hex.
pub(crate) fn new_key() -> Result<String, getrandom::Error> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b)?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// `e` without the key (a DuckDB error may quote the statement).
pub(crate) fn redact(e: impl ToString, key: &str) -> String {
    e.to_string().replace(key, "…")
}

/// A SQL string literal.
pub(crate) fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

// ---------------------------------------------------------------------------
// Where DBine's own DuckDB instances download extensions from

/// The app-wide setting (Settings › General): the repository every
/// extension DBine installs itself comes from (`httpfs` here, `spatial` and
/// `excel` for DataFrame SQL, the Python export's `INSTALL`s). Empty or
/// absent: DuckDB's own. A DuckDB connection has its own option for the
/// sessions it opens.
pub(crate) const EXTENSION_REPOSITORY_SETTING: &str = "duckdb.extensionRepository";

/// DuckDB's own repository: what an empty setting means, named in errors.
pub(crate) const DEFAULT_EXTENSION_REPOSITORY: &str = "http://extensions.duckdb.org";

/// What [`EXTENSION_REPOSITORY_SETTING`] must be.
pub(crate) const BAD_EXTENSION_REPOSITORY: &str = "El repositorio de extensiones de DuckDB tiene que ser una dirección http:// o https://, o una carpeta con su ruta completa.";

/// Whether `v` is an http(s) address with a host, or an absolute local path
/// (`/…`, `C:\…`, `\\server\…`), with no control characters. The same rule
/// as the DuckDB connection's "Repositorio de extensiones" option.
pub(crate) fn valid_extension_repository(v: &str) -> bool {
    if v.chars().any(char::is_control) {
        return false;
    }
    let lower = v.to_ascii_lowercase();
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        return !host.is_empty() && !rest.contains(char::is_whitespace);
    }
    if v.contains("://") {
        return false;
    }
    let b = v.as_bytes();
    v.starts_with('/')
        || v.starts_with("\\\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

/// The setting's value as stored: `None` when empty, a valid value trimmed,
/// [`BAD_EXTENSION_REPOSITORY`] for anything else (a value that came from
/// elsewhere, as a synced backup, is checked again where it's used).
pub(crate) fn extension_repository_of(v: Option<&Value>) -> Result<Option<String>, &'static str> {
    let Some(v) = v.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(s) = v.as_str().map(str::trim) else {
        return Err(BAD_EXTENSION_REPOSITORY);
    };
    if s.is_empty() {
        Ok(None)
    } else if valid_extension_repository(s) {
        Ok(Some(s.to_string()))
    } else {
        Err(BAD_EXTENSION_REPOSITORY)
    }
}

/// The statements that point `INSTALL` and DuckDB's automatic installs at
/// `repo` (checked first), the value as an escaped literal: the two
/// settings the DuckDB connection's option sets too.
pub(crate) fn extension_repository_sql(repo: &str) -> Result<String, &'static str> {
    if !valid_extension_repository(repo) {
        return Err(BAD_EXTENSION_REPOSITORY);
    }
    let lit = lit(repo);
    Ok(format!(
        "SET custom_extension_repository = {lit}; SET autoinstall_extension_repository = {lit}"
    ))
}

/// The app's state, where [`extension_repository`] reads the setting from
/// (registered by `AppState::new`; weak, so it never keeps it alive).
static STORE: std::sync::RwLock<std::sync::Weak<dbine_core::StateStore>> =
    std::sync::RwLock::new(std::sync::Weak::new());

/// Read [`EXTENSION_REPOSITORY_SETTING`] from `store` from now on.
pub(crate) fn register_store(store: &std::sync::Arc<dbine_core::StateStore>) {
    if let Ok(mut s) = STORE.write() {
        *s = std::sync::Arc::downgrade(store);
    }
}

/// The repository set in Settings, read when a DuckDB instance is set up
/// (so a change applies to the instances opened after it). `Ok(None)`:
/// DuckDB's own (also with no app state, as in tests).
pub(crate) fn extension_repository() -> Result<Option<String>, &'static str> {
    let store = STORE.read().ok().and_then(|s| s.upgrade());
    let Some(store) = store else {
        return Ok(None);
    };
    extension_repository_of(
        store
            .get_setting(EXTENSION_REPOSITORY_SETTING)
            .ok()
            .flatten()
            .as_ref(),
    )
}

/// The DuckDB drivers' connection option with their own extension
/// repository (`dbine_driver_duckdb::EXTENSION_REPOSITORY`; release builds
/// don't compile that crate into the app).
pub(crate) const CONNECTION_EXTENSION_REPOSITORY: &str = "extension_repository";

/// The drivers whose connections have [`CONNECTION_EXTENSION_REPOSITORY`].
const DRIVERS_WITH_EXTENSION_REPOSITORY: [&str; 2] = ["duckdb", "duckdb_files"];

/// A DuckDB connection with no extension repository of its own (or a blank
/// one) gets `settings`, the one in Settings; its own wins, and no other
/// engine is touched, nor a DBine Enterprise connection (the company's
/// console sets its options).
pub(crate) fn inherit_extension_repository(cfg: &mut ConnectionConfig, settings: Option<&str>) {
    let Some(repo) = settings else { return };
    if !DRIVERS_WITH_EXTENSION_REPOSITORY.contains(&cfg.driver.as_str())
        || crate::enterprise::is_managed(cfg)
    {
        return;
    }
    let own = cfg
        .option(CONNECTION_EXTENSION_REPOSITORY)
        .is_some_and(|v| !v.trim().is_empty());
    if !own {
        cfg.options
            .insert(CONNECTION_EXTENSION_REPOSITORY.into(), repo.into());
    }
}

/// [`inherit_extension_repository`] with the one in `store`'s Settings now,
/// before a connection's session opens. A setting that can't be read, or
/// isn't valid (it never is kept so), is left out, not a connect error
/// about a field the connection doesn't have.
pub(crate) fn inherit_settings_extension_repository(
    store: &dbine_core::StateStore,
    cfg: &mut ConnectionConfig,
) {
    if !DRIVERS_WITH_EXTENSION_REPOSITORY.contains(&cfg.driver.as_str()) {
        return;
    }
    let setting = store
        .get_setting(EXTENSION_REPOSITORY_SETTING)
        .ok()
        .flatten();
    match extension_repository_of(setting.as_ref()) {
        Ok(repo) => inherit_extension_repository(cfg, repo.as_deref()),
        Err(e) => tracing::warn!("DuckDB extension repository in Settings ignored: {e}"),
    }
}

/// `e` (an extension that couldn't be installed or loaded) with the
/// repository it was looked for in, so a wrong mirror is obvious.
pub(crate) fn extension_error(e: &str, repo: Option<&str>) -> String {
    format!(
        "{e} (repositorio de extensiones de DuckDB: {})",
        repo.unwrap_or(DEFAULT_EXTENSION_REPOSITORY)
    )
}

/// `LOAD name`, installing it first when it isn't on disk yet, with
/// `repo` (or DuckDB's own) set as the repository before either. `name` is
/// one of the callers' constants (`httpfs`, `spatial`, `excel`), never
/// user text. The error names the repository ([`extension_error`]).
pub(crate) async fn load_extension_from(
    s: &mut dyn Session,
    name: &str,
    repo: Option<&str>,
) -> Result<(), String> {
    if let Some(repo) = repo {
        let sql = extension_repository_sql(repo).map_err(String::from)?;
        exec(s, &sql)
            .await
            .map_err(|e| extension_error(&e.to_string(), Some(repo)))?;
    }
    if exec(s, &format!("LOAD {name}")).await.is_ok() {
        return Ok(());
    }
    exec(s, &format!("INSTALL {name}; LOAD {name}"))
        .await
        .map(|_| ())
        .map_err(|e| extension_error(&e.to_string(), repo))
}

/// No extension loads or installs by itself (only `httpfs`, explicitly).
pub(crate) const NO_EXTENSIONS: &str = "SET autoinstall_known_extensions = false; \
SET autoload_known_extensions = false; \
SET allow_community_extensions = false; \
SET allow_unsigned_extensions = false";

/// [`settings_sql_with`] at the default memory limit (what the results
/// store's tests check).
#[cfg(test)]
pub(crate) fn settings_sql(dir: &Path) -> Vec<String> {
    settings_sql_with(dir, MEMORY_LIMIT)
}

/// The memory DuckDB may take when the caller doesn't say (the results
/// store's); past it, it spills to the encrypted temp files.
pub(crate) const MEMORY_LIMIT: &str = "1GB";

/// The settings that must hold before anything is written. `httpfs` must
/// be loaded first: DuckDB's built-in crypto only reads encrypted files;
/// writing them securely takes the OpenSSL one `httpfs` brings (verified:
/// without it, `ATTACH … ENCRYPTION_KEY` is refused unless
/// `force_mbedtls_unsafe`, which is never set here and is checked).
pub(crate) fn settings_sql_with(dir: &Path, memory_limit: &str) -> Vec<String> {
    vec![
        format!(
            "SET temp_directory = {}",
            lit(&dir.join("tmp").to_string_lossy())
        ),
        "SET temp_file_encryption = true".into(),
        format!("SET memory_limit = {}", lit(memory_limit)),
    ]
}

/// Attach `file` of `dir` encrypted with `key`, as `alias`.
pub(crate) fn attach_sql(dir: &Path, file: &str, alias: &str, key: &str) -> String {
    format!(
        "ATTACH {} AS {alias} (ENCRYPTION_KEY {})",
        lit(&dir.join(file).to_string_lossy()),
        lit(key)
    )
}

/// After `USE <alias>` (see [`lock`]): nothing else can be attached, read
/// or written, and no setting can change.
pub(crate) const LOCK: &[&str] = &[
    "SET enable_external_access = false",
    "SET lock_configuration = true",
];

/// What [`lock`] checks: temp files encrypted, configuration locked, the
/// file encrypted and in use, the unsafe crypto and unsigned extensions off.
fn check_sql(alias: &str) -> String {
    format!(
        "SELECT current_setting('temp_file_encryption')::VARCHAR, \
current_setting('lock_configuration')::VARCHAR, \
current_setting('enable_external_access')::VARCHAR, \
(SELECT encrypted::VARCHAR FROM duckdb_databases() WHERE database_name = {}), \
current_database(), \
current_setting('force_mbedtls_unsafe')::VARCHAR, \
current_setting('allow_unsigned_extensions')::VARCHAR",
        lit(alias)
    )
}

/// The values [`check_sql`] must give, in its order (lowercase).
fn expected(alias: &str) -> [String; 7] {
    [
        "true".into(),
        "true".into(),
        "false".into(),
        "true".into(),
        alias.to_ascii_lowercase(),
        "false".into(),
        "false".into(),
    ]
}

pub(crate) enum SetupError {
    /// The file is there but this key doesn't open it (or it's damaged).
    Unreadable,
    /// `httpfs` couldn't be loaded (not downloaded yet and no network).
    Crypto(String),
    Other(String),
}

impl SetupError {
    /// What went wrong, without the key (for a log or an error message).
    pub(crate) fn reason(&self) -> String {
        match self {
            SetupError::Unreadable => "the file doesn't open with this key".into(),
            SetupError::Crypto(e) | SetupError::Other(e) => e.clone(),
        }
    }
}

/// Step 1: extensions off, `httpfs` loaded (installed if it isn't yet),
/// temp files in `dir/tmp` and encrypted, the memory limit.
pub(crate) async fn configure(
    s: &mut dyn Session,
    dir: &Path,
    key: &str,
) -> Result<(), SetupError> {
    configure_with(s, dir, key, MEMORY_LIMIT).await
}

/// [`configure`] with another memory limit.
pub(crate) async fn configure_with(
    s: &mut dyn Session,
    dir: &Path,
    key: &str,
    memory_limit: &str,
) -> Result<(), SetupError> {
    let repo = extension_repository().map_err(|e| SetupError::Crypto(e.into()))?;
    configure_from(s, dir, key, memory_limit, repo.as_deref()).await
}

/// [`configure_with`], `httpfs` installed from `repo` (DuckDB's own when
/// `None`) when it isn't on disk yet.
pub(crate) async fn configure_from(
    s: &mut dyn Session,
    dir: &Path,
    key: &str,
    memory_limit: &str,
    repo: Option<&str>,
) -> Result<(), SetupError> {
    let other = |e: CommandError| SetupError::Other(redact(e, key));
    exec(s, NO_EXTENSIONS).await.map_err(other)?;
    load_extension_from(s, "httpfs", repo)
        .await
        .map_err(|e| SetupError::Crypto(redact(e, key)))?;
    for sql in settings_sql_with(dir, memory_limit) {
        exec(s, &sql).await.map_err(other)?;
    }
    Ok(())
}

/// An alias goes into `ATTACH … AS` and `USE` unquoted: only lowercase
/// letters and `_` (the callers' constants), so no caller can turn it into
/// SQL.
fn valid_alias(alias: &str) -> Result<(), SetupError> {
    if !alias.is_empty() && alias.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        Ok(())
    } else {
        Err(SetupError::Other(format!(
            "alias de base local inválido: {alias:?}"
        )))
    }
}

/// Step 2: attach `file` of `dir` as `alias`; a file this key can't open is
/// [`SetupError::Unreadable`].
pub(crate) async fn attach(
    s: &mut dyn Session,
    dir: &Path,
    file: &str,
    alias: &str,
    key: &str,
) -> Result<(), SetupError> {
    valid_alias(alias)?;
    exec(s, &attach_sql(dir, file, alias, key))
        .await
        .map_err(|e| {
            let e = redact(e, key);
            let lower = e.to_lowercase();
            if lower.contains("encryption key")
                || lower.contains("encrypted database")
                || lower.contains("not a valid duckdb database")
                || lower.contains("corrupt")
            {
                SetupError::Unreadable
            } else {
                SetupError::Other(e)
            }
        })?;
    Ok(())
}

/// Step 3: `USE alias`, lock everything down, then read the settings back:
/// any of them off and the session is refused.
pub(crate) async fn lock(s: &mut dyn Session, alias: &str, key: &str) -> Result<(), SetupError> {
    valid_alias(alias)?;
    let other = |e: CommandError| SetupError::Other(redact(e, key));
    exec(s, &format!("USE {alias}")).await.map_err(other)?;
    for sql in LOCK {
        exec(s, sql).await.map_err(other)?;
    }
    let out = exec(s, &check_sql(alias)).await.map_err(other)?;
    let row: Vec<String> = first_row(&out)
        .iter()
        .map(|v| v.as_str().unwrap_or_default().to_ascii_lowercase())
        .collect();
    if row != expected(alias) {
        return Err(SetupError::Other(format!(
            "la base local «{alias}» no quedó aislada: {row:?}"
        )));
    }
    Ok(())
}

/// A DuckDB instance of its own: in memory, the driver's `isolated` option.
pub(crate) fn config() -> ConnectionConfig {
    let mut cfg = ConnectionConfig {
        driver: "duckdb".into(),
        host: ":memory:".into(),
        ..Default::default()
    };
    cfg.options.insert("isolated".into(), "true".into());
    cfg
}

/// A session on a DuckDB instance of its own ([`config`]), downloaded on
/// first use like any DuckDB session.
pub(crate) async fn open_session() -> dbine_driver::Result<Box<dyn Session>> {
    dbine_drivers::open_session(&config(), None).await
}

/// The DuckDB driver's `no_download` option (`dbine_driver_duckdb::NO_DOWNLOAD`;
/// release builds don't compile that crate into the app, its host serves it).
const NO_DOWNLOAD: &str = "no_download";

/// [`config`] that never downloads DuckDB's library: the driver answers
/// `Unsupported` when it isn't loaded or on disk yet.
pub(crate) fn config_without_download() -> ConnectionConfig {
    let mut cfg = config();
    cfg.options.insert(NO_DOWNLOAD.into(), "true".into());
    cfg
}

/// Whether the DuckDB driver is here: release builds download each
/// driver's host apart, and connecting to one not on disk downloads it.
#[cfg(feature = "plugins")]
fn driver_on_disk() -> bool {
    // Its package (the driver crate's feature), not a label to translate.
    const PACKAGE: &str = "duckdb";
    dbine_drivers::plugins::updater()
        .info(PACKAGE)
        .is_some_and(|i| i.installed.is_some())
}

/// Built in (or left out of the build: then there is no DuckDB at all).
#[cfg(not(feature = "plugins"))]
fn driver_on_disk() -> bool {
    true
}

/// [`open_session`] only when DuckDB is here already (its driver and its
/// library, on disk or loaded): `None` otherwise. It never downloads
/// either; asked again once a DuckDB session downloaded them, it opens.
pub(crate) async fn open_session_if_installed() -> dbine_driver::Result<Option<Box<dyn Session>>> {
    if !driver_on_disk() {
        return Ok(None);
    }
    match dbine_drivers::open_session(&config_without_download(), None).await {
        Ok(s) => Ok(Some(s)),
        // Not downloaded yet, not published for this platform, or no DuckDB
        // driver in this build.
        Err(dbine_driver::Error::Unsupported(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Delete files, trying again for a moment while one is still open (on
/// Windows a file DuckDB hasn't let go of yet can't be deleted).
pub(crate) async fn remove_paths(paths: &[PathBuf]) {
    for _ in 0..20 {
        let left: Vec<&PathBuf> = paths
            .iter()
            .filter(|p| match std::fs::remove_file(p) {
                Ok(()) => false,
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            })
            .collect();
        if left.is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Delete a folder and all it holds, trying again for a moment as
/// [`remove_paths`] does. `false`: something is still there.
pub(crate) async fn remove_dir(dir: &Path) -> bool {
    for _ in 0..20 {
        match std::fs::remove_dir_all(dir) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            _ => return true,
        }
    }
    !dir.exists()
}

/// Run `sql`; an error in the outcome is an error.
pub(crate) async fn exec(s: &mut dyn Session, sql: &str) -> CommandResult<QueryOutcome> {
    let mut out = QueryOutcome::default();
    s.execute(sql, 1_000, &mut out).await?;
    match out.error.take() {
        Some(e) => Err(CommandError::Sql(e)),
        None => Ok(out),
    }
}

pub(crate) fn first_row(out: &QueryOutcome) -> Vec<Value> {
    out.results
        .iter()
        .find(|r| !r.columns.is_empty())
        .and_then(|r| r.rows.first())
        .cloned()
        .unwrap_or_default()
}

pub(crate) fn first_value(out: &QueryOutcome) -> Option<&Value> {
    out.results
        .iter()
        .find(|r| !r.columns.is_empty())
        .and_then(|r| r.rows.first())
        .and_then(|r| r.first())
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_plain_aliases_are_accepted() {
        assert!(super::valid_alias("store").is_ok());
        assert!(super::valid_alias("cmp").is_ok());
        for bad in ["", "Store", "x; DROP", "a b", "a.b", "\"a\"", "a1"] {
            assert!(super::valid_alias(bad).is_err(), "{bad:?}");
        }
    }

    use super::*;

    #[test]
    fn the_catalog_read_never_downloads_duckdb() {
        let cfg = config_without_download();
        assert_eq!(cfg.driver, "duckdb");
        assert_eq!(cfg.option("isolated"), Some("true"));
        assert_eq!(cfg.option(NO_DOWNLOAD), Some("true"));
        // The usual session downloads on first use.
        assert_eq!(config().option(NO_DOWNLOAD), None);
    }

    #[test]
    fn the_check_follows_the_alias() {
        let sql = check_sql("cmp");
        assert!(sql.contains("database_name = 'cmp'"), "{sql}");
        assert_eq!(expected("cmp")[4], "cmp");
        assert_eq!(expected("store")[4], "store");
        // Every value the store checked before, in its order.
        assert_eq!(
            expected("store"),
            ["true", "true", "false", "true", "store", "false", "false"].map(String::from)
        );
        let e = SetupError::Other("x".into());
        assert_eq!(e.reason(), "x");
    }

    // -----------------------------------------------------------------------
    // The extension repository

    use async_trait::async_trait;
    use dbine_driver::{ColumnInfo, DbObject, ObjectRef};

    /// A session that records what it runs. `LOAD` fails unless the
    /// extension is `on_disk`; `INSTALL` fails with `install_error`.
    #[derive(Default)]
    struct Recorder {
        ran: Vec<String>,
        on_disk: bool,
        install_error: Option<String>,
    }

    #[async_trait]
    impl Session for Recorder {
        async fn server_version(&mut self) -> dbine_driver::Result<String> {
            unimplemented!()
        }
        async fn list_databases(&mut self) -> dbine_driver::Result<Vec<String>> {
            unimplemented!()
        }
        async fn list_objects(&mut self) -> dbine_driver::Result<Vec<DbObject>> {
            unimplemented!()
        }
        async fn columns(&mut self, _: &ObjectRef) -> dbine_driver::Result<Vec<ColumnInfo>> {
            unimplemented!()
        }
        async fn definition(&mut self, _: &ObjectRef) -> dbine_driver::Result<Option<String>> {
            unimplemented!()
        }
        fn browse_query(&self, _: &ObjectRef, _: u32) -> String {
            unimplemented!()
        }
        async fn execute(
            &mut self,
            text: &str,
            _: usize,
            out: &mut QueryOutcome,
        ) -> dbine_driver::Result<()> {
            self.ran.push(text.to_string());
            if text.starts_with("LOAD ") && !self.on_disk {
                out.error = Some("Extension not found".into());
            } else if text.starts_with("INSTALL ") {
                if let Some(e) = &self.install_error {
                    out.error = Some(e.clone());
                } else {
                    self.on_disk = true;
                }
            }
            Ok(())
        }
    }

    impl Recorder {
        fn at(&self, starts: &str) -> usize {
            self.ran
                .iter()
                .position(|s| s.starts_with(starts))
                .unwrap_or_else(|| panic!("no {starts:?} in {:?}", self.ran))
        }
    }

    #[test]
    fn repositories_are_http_addresses_or_full_paths() {
        for ok in [
            "https://mirror.example.com/duckdb",
            "http://10.0.0.5:8080/ext",
            "HTTPS://Mirror.Example.com",
            "/srv/duckdb-extensions",
            "C:\\duckdb\\extensions",
            "d:/ext",
            "\\\\server\\share\\ext",
            "/srv/it's ext",
        ] {
            assert!(valid_extension_repository(ok), "{ok}");
        }
        for bad in [
            "",
            "mirror.example.com",
            "https://",
            "https:///path",
            "https://host/a b",
            "ftp://host/ext",
            "s3://bucket/ext",
            "relative/dir",
            "./ext",
            "C:relative",
            "/srv/ext\nSET x = 1",
            "/srv/ext\u{0}",
        ] {
            assert!(!valid_extension_repository(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_setting_is_read_trimmed_and_checked() {
        use serde_json::json;
        assert_eq!(extension_repository_of(None), Ok(None));
        assert_eq!(extension_repository_of(Some(&json!(null))), Ok(None));
        assert_eq!(extension_repository_of(Some(&json!("  "))), Ok(None));
        assert_eq!(
            extension_repository_of(Some(&json!(" https://m.example.com/x "))),
            Ok(Some("https://m.example.com/x".into()))
        );
        for bad in [json!("relative"), json!(7), json!({"x": 1})] {
            assert_eq!(
                extension_repository_of(Some(&bad)),
                Err(BAD_EXTENSION_REPOSITORY),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_duckdb_connection_without_a_repository_of_its_own_takes_the_one_in_settings() {
        let mirror = Some("https://m.example.com");
        let conn = |driver: &str, own: Option<&str>| {
            let mut cfg = ConnectionConfig {
                driver: driver.into(),
                ..Default::default()
            };
            if let Some(v) = own {
                cfg.options
                    .insert(CONNECTION_EXTENSION_REPOSITORY.into(), v.into());
            }
            cfg
        };
        let repo = |cfg: &ConnectionConfig| {
            cfg.option(CONNECTION_EXTENSION_REPOSITORY)
                .map(str::to_string)
        };
        // None of its own, or a blank one: Settings', on both DuckDB drivers.
        for (driver, own) in [
            ("duckdb", None),
            ("duckdb", Some("  ")),
            ("duckdb_files", None),
        ] {
            let mut cfg = conn(driver, own);
            inherit_extension_repository(&mut cfg, mirror);
            assert_eq!(repo(&cfg).as_deref(), mirror, "{driver} {own:?}");
        }
        // Its own wins.
        let mut cfg = conn("duckdb", Some("/srv/own"));
        inherit_extension_repository(&mut cfg, mirror);
        assert_eq!(repo(&cfg).as_deref(), Some("/srv/own"));
        // Nothing in Settings: as it was.
        let mut cfg = conn("duckdb", None);
        inherit_extension_repository(&mut cfg, None);
        assert_eq!(repo(&cfg), None);
        // Another engine never gets it.
        let mut cfg = conn("postgres", None);
        inherit_extension_repository(&mut cfg, mirror);
        assert_eq!(repo(&cfg), None);
        // Nor a DBine Enterprise connection: the company's console sets it.
        let mut cfg = conn("duckdb", None);
        cfg.options
            .insert(crate::enterprise::PROFILE_OPTION.into(), "p1".into());
        inherit_extension_repository(&mut cfg, mirror);
        assert_eq!(repo(&cfg), None);
    }

    #[test]
    fn the_repository_is_quoted_as_a_literal() {
        assert_eq!(
            extension_repository_sql("https://ext.example.com/duckdb").unwrap(),
            "SET custom_extension_repository = 'https://ext.example.com/duckdb'; \
             SET autoinstall_extension_repository = 'https://ext.example.com/duckdb'"
        );
        let sql = extension_repository_sql("/srv/it's'; INSTALL evil; --").unwrap();
        assert_eq!(
            sql,
            "SET custom_extension_repository = '/srv/it''s''; INSTALL evil; --'; \
             SET autoinstall_extension_repository = '/srv/it''s''; INSTALL evil; --'"
        );
        // Anything that isn't a repository never reaches SQL.
        assert_eq!(
            extension_repository_sql("x'; DROP TABLE t; --"),
            Err(BAD_EXTENSION_REPOSITORY)
        );
        assert_eq!(
            extension_repository_sql("/srv/x\n'; DROP TABLE t"),
            Err(BAD_EXTENSION_REPOSITORY)
        );
    }

    #[tokio::test]
    async fn the_results_store_sets_the_repository_before_installing_httpfs() {
        let mut s = Recorder::default();
        let dir = Path::new("/tmp/dbine-store");
        assert!(
            configure_from(&mut s, dir, "k", MEMORY_LIMIT, Some("/srv/mirror"))
                .await
                .is_ok()
        );
        let set = s.at("SET custom_extension_repository = '/srv/mirror'");
        assert!(s.ran[set].contains("SET autoinstall_extension_repository = '/srv/mirror'"));
        assert!(set < s.at("LOAD httpfs"), "{:?}", s.ran);
        assert!(s.at("LOAD httpfs") < s.at("INSTALL httpfs"), "{:?}", s.ran);
        // No extension installs by itself before it either.
        assert!(s.at("SET autoinstall_known_extensions = false") < set);

        // Without one, DuckDB's own: nothing is set.
        let mut s = Recorder::default();
        assert!(configure_from(&mut s, dir, "k", MEMORY_LIMIT, None)
            .await
            .is_ok());
        assert!(
            !s.ran.iter().any(|q| q.contains("extension_repository")),
            "{:?}",
            s.ran
        );
        assert!(s.at("INSTALL httpfs") > 0);
    }

    #[tokio::test]
    async fn an_install_error_names_the_repository() {
        let mut s = Recorder {
            install_error: Some("HTTP 404 Not Found".into()),
            ..Default::default()
        };
        let Err(e) = configure_from(
            &mut s,
            Path::new("/tmp/x"),
            "secretkey",
            MEMORY_LIMIT,
            Some("https://mirror.example.com/duckdb"),
        )
        .await
        else {
            panic!("the install fails");
        };
        assert!(matches!(e, SetupError::Crypto(_)));
        assert_eq!(
            e.reason(),
            "HTTP 404 Not Found (repositorio de extensiones de DuckDB: https://mirror.example.com/duckdb)"
        );

        // DuckDB's own, by its address.
        let mut s = Recorder {
            install_error: Some("Could not establish connection".into()),
            ..Default::default()
        };
        let e = load_extension_from(&mut s, "excel", None)
            .await
            .unwrap_err();
        assert_eq!(
            e,
            format!(
                "Could not establish connection (repositorio de extensiones de DuckDB: {DEFAULT_EXTENSION_REPOSITORY})"
            )
        );
    }

    #[tokio::test]
    async fn an_extension_on_disk_is_loaded_without_installing() {
        let mut s = Recorder {
            on_disk: true,
            ..Default::default()
        };
        load_extension_from(&mut s, "spatial", Some("/srv/mirror"))
            .await
            .unwrap();
        assert!(s.at("SET custom_extension_repository") < s.at("LOAD spatial"));
        assert!(
            !s.ran.iter().any(|q| q.starts_with("INSTALL")),
            "{:?}",
            s.ran
        );
    }

    #[tokio::test]
    async fn dataframe_sql_sets_the_repository_before_installing_its_extension() {
        use crate::notebook::files::{load_extension_from as files_load, ExtensionUse};
        for (name, what) in [
            ("spatial", ExtensionUse::CellSpatial),
            ("excel", ExtensionUse::ReadWorkbook),
            ("spatial", ExtensionUse::ReadGeoFiles),
        ] {
            let mut s = Recorder::default();
            files_load(&mut s, name, what, Some("https://m.example.com"))
                .await
                .unwrap();
            let set = s.at("SET custom_extension_repository = 'https://m.example.com'");
            assert!(set < s.at(&format!("INSTALL {name}")), "{:?}", s.ran);

            let mut s = Recorder {
                install_error: Some("404".into()),
                ..Default::default()
            };
            let e = files_load(&mut s, name, what, Some("/srv/wrong"))
                .await
                .unwrap_err()
                .to_string();
            assert!(
                e.contains(&format!("no se pudo cargar la extensión {name} de DuckDB"))
                    && e.ends_with("404 (repositorio de extensiones de DuckDB: /srv/wrong)"),
                "{e}"
            );
        }
    }

    // Live, on a real DuckDB: an extension is installed from a local folder
    // repository, with no network. The folder serves the signed file DuckDB
    // already keeps on this machine (DuckDB refuses unsigned ones, and
    // DBine never allows them).

    /// A folder of its own under the system's temp folder.
    fn temp_dir(what: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let d = std::env::temp_dir().join(format!(
            "dbine-ext-repo-{what}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn text(v: &Value) -> String {
        v.as_str().map(String::from).unwrap_or_default()
    }

    #[tokio::test]
    async fn an_extension_installs_from_a_local_folder_repository_offline() {
        let Ok(mut probe) = open_session().await else {
            eprintln!("skipped: DuckDB isn't available on this machine");
            return;
        };
        // An extension DuckDB keeps on disk already (signed, as downloaded),
        // its version folder and its platform.
        let out = exec(
            probe.as_mut(),
            "SELECT e.extension_name, e.install_path, v.library_version, p.platform \
             FROM duckdb_extensions() e, pragma_version() v, pragma_platform() p \
             WHERE e.installed AND e.install_mode = 'REPOSITORY' \
             AND e.extension_name IN ('excel', 'httpfs', 'spatial') \
             ORDER BY e.extension_name LIMIT 1",
        )
        .await
        .expect("the catalog reads");
        drop(probe);
        let row = first_row(&out);
        if row.is_empty() {
            eprintln!(
                "skipped: no excel, httpfs or spatial installed from DuckDB's repository on this \
                 machine, so there's no signed file to serve from a folder offline"
            );
            return;
        }
        let (name, file, version, platform) =
            (text(&row[0]), text(&row[1]), text(&row[2]), text(&row[3]));
        let repo = temp_dir("repo");
        let ext_dir = temp_dir("installed");
        let served = repo.join(&version).join(&platform);
        std::fs::create_dir_all(&served).unwrap();
        std::fs::copy(&file, served.join(format!("{name}.duckdb_extension"))).unwrap();
        let repo_text = repo.to_string_lossy().to_string();

        let result = async {
            let mut s = open_session().await.map_err(|e| e.to_string())?;
            // An empty extensions folder: the extension isn't there yet.
            exec(
                s.as_mut(),
                &format!(
                    "SET extension_directory = {}",
                    lit(&ext_dir.to_string_lossy())
                ),
            )
            .await
            .map_err(|e| e.to_string())?;
            exec(s.as_mut(), NO_EXTENSIONS)
                .await
                .map_err(|e| e.to_string())?;
            load_extension_from(s.as_mut(), &name, Some(&repo_text)).await?;
            let out = exec(
                s.as_mut(),
                &format!(
                    "SELECT installed_from, loaded FROM duckdb_extensions() WHERE extension_name = {}",
                    lit(&name)
                ),
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok::<_, String>(first_row(&out))
        }
        .await;

        // An empty repository: the error names it.
        let empty = temp_dir("empty");
        let empty_text = empty.to_string_lossy().to_string();
        let missing = async {
            let mut s = open_session().await.map_err(|e| e.to_string())?;
            exec(
                s.as_mut(),
                &format!(
                    "SET extension_directory = {}",
                    lit(&temp_dir_in(&empty, "installed").to_string_lossy())
                ),
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok::<_, String>(load_extension_from(s.as_mut(), &name, Some(&empty_text)).await)
        }
        .await;

        for d in [&repo, &ext_dir, &empty] {
            let _ = std::fs::remove_dir_all(d);
        }
        let row = result.expect("installs from the folder");
        assert_eq!(text(&row[0]), repo_text, "{row:?}");
        assert_eq!(row[1], Value::Bool(true), "{row:?}");
        let e = missing.expect("a session").expect_err("nothing to install");
        assert!(
            e.ends_with(&format!(
                "(repositorio de extensiones de DuckDB: {empty_text})"
            )),
            "{e}"
        );
    }

    fn temp_dir_in(parent: &Path, what: &str) -> PathBuf {
        let d = parent.join(what);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
}
