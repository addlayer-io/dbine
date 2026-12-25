use crate::error::{CommandError, CommandResult};
use dashmap::DashMap;
use dbine_core::secret_sources::SecretSources;
use dbine_core::secrets::{self, Secrets};
use dbine_core::StateStore;
use dbine_driver::{ConnectionConfig, DriverInfo, Session};
use std::sync::Arc;
use tokio::sync::{Mutex, Notify};

/// A live session: one connection to one database. Explorer calls share a
/// session per database (`meta:` keys); each editor tab has its own.
pub struct SessionEntry {
    pub connection_id: String,
    pub database: String,
    pub session: Mutex<Box<dyn Session>>,
    /// Wakes the running statement's `select!` to drop it.
    pub cancel: Notify,
    /// Set by `cancel_query`: long jobs (scripts, imports) check it between
    /// steps, where no statement is waiting on `cancel`.
    pub cancelled: std::sync::atomic::AtomicBool,
    pub interrupter: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The session commits each statement: it starts as the connection's
    /// «autocommit» option says (on when missing), and follows the tab's
    /// Auto/Manual toggle after that.
    pub autocommit: std::sync::atomic::AtomicBool,
    /// The database a statement switched the session to (T-SQL `USE`…, see
    /// `QueryOutcome::database`): the tab now asks for it and keeps this
    /// session instead of opening a new one.
    pub switched_to: std::sync::Mutex<Option<String>>,
    /// The session's own id as the engine's process list shows it
    /// (`Session::own_process_id`), read once, on the first editor run of a
    /// driver that reports statement progress (#231). A new session (a
    /// reconnect) starts without it.
    pub process_id: std::sync::OnceLock<Option<String>>,
}

/// Whether a new session commits each statement: drivers with an
/// «autocommit» connection option (Oracle, Firebird) open it off when the
/// option is off, so the tab's Auto toggle has to switch it on.
fn starts_in_autocommit(cfg: &ConnectionConfig) -> bool {
    cfg.option("autocommit").is_none_or(|v| v == "true")
}

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<StateStore>,
    pub sessions: Arc<DashMap<String, Arc<SessionEntry>>>,
    /// Secrets typed this run for connections that don't keep theirs.
    pub typed_secrets: Arc<DashMap<String, Secrets>>,
    /// Secrets read from the keychain this run: macOS may ask the user
    /// before each read, so it's read once per connection per run.
    pub keychain_cache: Arc<DashMap<String, Secrets>>,
    /// Cloud backup (set once at startup: it holds a copy of this state).
    pub sync: Arc<std::sync::OnceLock<crate::sync::SyncManager>>,
    /// Connections' SSH tunnels.
    pub tunnels: Arc<crate::tunnels::Tunnels>,
    /// The explorer's cache (`cache.db`); unset if it couldn't be opened,
    /// and then the explorer simply waits for the server as before.
    pub cache: Arc<std::sync::OnceLock<dbine_core::ExplorerCache>>,
    /// The editor's function catalogs read this run, per connection and
    /// database (`function_catalog`); a connection's go when it closes.
    pub functions: Arc<crate::commands::functions::FunctionCatalogs>,
    /// Sessions being opened, by key: callers that ask for the same key
    /// while it opens wait for that attempt and share its outcome instead
    /// of each starting a connect of their own (see `session`).
    opening: Arc<DashMap<String, Arc<OpenGate>>>,
    /// Per connection, woken by a disconnect: a session still opening (a
    /// server or tunnel that doesn't answer) gives up at once instead of
    /// finishing after the user let go of the connection.
    disconnects: Arc<DashMap<String, Arc<Notify>>>,
    /// Whole object lists read for drivers without their own
    /// `list_objects_page`, by `meta_key`: the explorer's pages of a
    /// database come out of one read for a while (see `list_object_page`).
    pub object_lists: Arc<DashMap<String, KeptObjectList>>,
    /// Long jobs' cancels by their session key (`search:<id>`), registered
    /// before their session connects and kept across the sessions they
    /// open: `cancel_query` reaches the job while it is still connecting
    /// and after it replaces its session.
    pub job_cancels: Arc<DashMap<String, Arc<JobCancel>>>,
}

/// A job's cancel (see `AppState::job_cancels`): a flag the job checks
/// between steps and a wake-up for the step that waits.
#[derive(Default)]
pub struct JobCancel {
    requested: std::sync::atomic::AtomicBool,
    wake: Notify,
}

impl JobCancel {
    pub fn request(&self) {
        // Set first: a waiter that enabled its wake-up and then checks the
        // flag can't miss it.
        self.requested
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    pub fn requested(&self) -> bool {
        self.requested.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The wake-up: enable it (`Notified::enable`) before checking
    /// [`Self::requested`], so a request in between isn't lost.
    pub fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.wake.notified()
    }
}

/// A whole object list and when it was read (see `AppState::object_lists`).
pub type KeptObjectList = (std::time::Instant, Arc<Vec<dbine_driver::DbObject>>);

/// One key's opening: held while a session is opened; remembers the last
/// failure so whoever waited for that attempt gets its error too.
#[derive(Default)]
struct OpenGate {
    last_failure: Mutex<Option<(std::time::Instant, CommandError)>>,
}

/// The app, for events sent from here; set once at startup.
static APP: std::sync::OnceLock<tauri::AppHandle> = std::sync::OnceLock::new();

pub fn set_app_handle(app: tauri::AppHandle) {
    let _ = APP.set(app);
}

/// The app's state, from code that runs outside a command (DBine
/// Enterprise's sync closing the sessions of access that ended).
pub fn app_state() -> Option<AppState> {
    use tauri::Manager;
    Some(APP.get()?.try_state::<AppState>()?.inner().clone())
}

/// Whether a connection has an open session; `None` before the app is set
/// up (tests). Vault's database leases aren't renewed for a connection that
/// has none (secret_sources/vault_db.rs).
pub fn connection_in_use(connection_id: &str) -> Option<bool> {
    use tauri::Manager;
    let app = APP.get()?;
    let state = app.try_state::<AppState>()?;
    let open = state
        .sessions
        .iter()
        .any(|e| e.connection_id == connection_id);
    Some(open)
}

/// A session on the connection's driver: here, or for the company's
/// connections, through DBine Enterprise's gateway.
/// `setup`: the connection's "On connect" statements, run first in the
/// session (crate::on_connect).
async fn open_driver_session(
    cfg: &ConnectionConfig,
    database: Option<&str>,
    dedicated: bool,
    setup: Option<&crate::on_connect::Setup>,
) -> CommandResult<Box<dyn Session>> {
    if crate::enterprise::is_managed(cfg) {
        return crate::enterprise::open_session(cfg, database, dedicated).await;
    }
    crate::on_connect::open(cfg, database, setup).await
}

pub fn meta_key(connection_id: &str, database: &str) -> String {
    format!("meta:{connection_id}:{database}")
}

/// Which of a database's structure-read sessions a read waits on. Each lane
/// is a session of its own, so a slow read on one never queues another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Everything that isn't the tree or long: the editor's autocomplete
    /// columns, the pickers, the dialogs.
    Default,
    /// The explorer tree's reads (the object list, an expanded object's
    /// columns and indexes, the login's permissions, a key search): what
    /// the user is waiting to see, never behind the editor or a long read.
    Tree,
    /// Reads that may take minutes on a big database: a whole schema (a
    /// compare, a migration, a snapshot), a dependents scan, the lineage.
    /// It holds up to [`LONG_SESSIONS`] sessions, so two of them (the
    /// lineage the user opens while the background precompute reads the
    /// same database) run side by side instead of one waiting for the other.
    Long,
}

/// Sessions the long lane may open per database. A long read takes a free
/// one, opens another when all are busy, and waits only once this many are
/// busy (or the server or the company won't let one more open).
pub const LONG_SESSIONS: usize = 3;

impl Lane {
    fn sessions(self) -> usize {
        match self {
            Lane::Long => LONG_SESSIONS,
            Lane::Default | Lane::Tree => 1,
        }
    }
}

/// The session key of a database's structure reads on `lane`.
pub fn meta_lane_key(connection_id: &str, database: &str, lane: Lane) -> String {
    let base = meta_key(connection_id, database);
    match lane {
        Lane::Default => base,
        Lane::Tree => format!("{base}\u{1}tree"),
        Lane::Long => format!("{base}\u{1}long"),
    }
}

/// The key of the lane's `slot`-th session (the first is `meta_lane_key`).
fn meta_slot_key(connection_id: &str, database: &str, lane: Lane, slot: usize) -> String {
    let key = meta_lane_key(connection_id, database, lane);
    if slot == 0 {
        key
    } else {
        format!("{key}\u{1}{slot}")
    }
}

pub fn driver_info(id: &str) -> CommandResult<&'static DriverInfo> {
    dbine_drivers::find(id).map(|d| d.info()).ok_or_else(|| {
        CommandError::BadRequest(format!("esta versión no incluye el driver '{id}'"))
    })
}

/// A saved connection's config with its stored secrets, and what's left
/// to resolve at connect time.
struct StoredConfig {
    name: String,
    config: ConnectionConfig,
    sources: SecretSources,
    /// Vault tokens kept for the fields (`source_token:<field>`).
    tokens: Secrets,
    /// The SSH profile its tunnel uses: its sources are resolved as the
    /// profile's (its confirmations, its tokens).
    profile: Option<ProfileSources>,
}

struct ProfileSources {
    id: String,
    name: String,
    sources: SecretSources,
    tokens: Secrets,
}

/// The driver has secret fields besides the password in use here, without
/// a source: they're kept in the keychain even if the password isn't.
fn other_secret_fields(cfg: &ConnectionConfig, sources: &SecretSources) -> bool {
    driver_info(&cfg.driver)
        .map(|i| {
            i.fields.iter().any(|f| {
                f.secret
                    && f.key != "password"
                    && !sources.contains_key(f.key)
                    && field_applies(&i.fields, cfg, f.key)
            })
        })
        .unwrap_or(false)
}

/// Put secret values where the driver reads them: `password` in its field,
/// the rest in `options`.
pub fn apply_secrets(cfg: &mut ConnectionConfig, secrets: &Secrets) {
    for (k, v) in secrets {
        if k == "password" {
            cfg.password = Some(v.clone());
        } else {
            cfg.options.insert(k.clone(), v.clone());
        }
    }
}

/// Take secret values out of a config (they go to the keychain, not to the
/// state file). Only non-empty values are returned.
pub fn extract_secrets(cfg: &mut ConnectionConfig, info: &DriverInfo) -> Secrets {
    let mut out = Secrets::new();
    for f in info.fields.iter().filter(|f| f.secret) {
        let v = if f.key == "password" {
            cfg.password.take()
        } else {
            cfg.options.remove(f.key)
        };
        if let Some(v) = v.filter(|v| !v.is_empty()) {
            out.insert(f.key.to_string(), v);
        }
    }
    // The SSH tunnel's password and key passphrase.
    for key in crate::tunnels::SECRETS {
        if let Some(v) = cfg.options.remove(key).filter(|v| !v.is_empty()) {
            out.insert(key.to_string(), v);
        }
    }
    // Vault tokens typed for a field's source.
    out.extend(crate::secret_sources::take_tokens(cfg));
    out
}

/// The Enterprise rule of the disk cache: only the company's `ent-`
/// connections are subject to it, and `allows` is asked just for them.
pub fn cache_allowed_for(connection_id: &str, allows: impl FnOnce() -> bool) -> bool {
    !connection_id.starts_with("ent-") || allows()
}

impl AppState {
    pub fn new(store: StateStore) -> Self {
        let store = Arc::new(store);
        // DBine's own DuckDB instances read their extension repository there.
        crate::local_duckdb::register_store(&store);
        Self {
            store,
            sessions: Arc::new(DashMap::new()),
            typed_secrets: Arc::new(DashMap::new()),
            keychain_cache: Arc::new(DashMap::new()),
            sync: Arc::new(std::sync::OnceLock::new()),
            tunnels: Arc::default(),
            cache: Arc::new(std::sync::OnceLock::new()),
            functions: Arc::default(),
            opening: Arc::default(),
            disconnects: Arc::default(),
            object_lists: Arc::default(),
            job_cancels: Arc::default(),
        }
    }

    /// Keep the server's answer for the explorer's next opening. A failure
    /// only costs the next opening its head start.
    pub fn cache_put<T: serde::Serialize>(
        &self,
        connection_id: &str,
        database: &str,
        kind: &str,
        item: &str,
        value: &T,
    ) {
        let Some(cache) = self.cache.get() else {
            return;
        };
        if !self.cache_allowed(connection_id) {
            return;
        }
        match serde_json::to_string(value) {
            Ok(json) => {
                if let Err(e) = cache.put(connection_id, database, kind, item, &json) {
                    tracing::warn!("explorer cache write failed: {e}");
                }
            }
            Err(e) => tracing::warn!("explorer cache encode failed: {e}"),
        }
    }

    /// Whether this connection may reach the disk cache: the company's
    /// connections stay off it unless it allows it (`explorer_cache`).
    pub fn cache_allowed(&self, connection_id: &str) -> bool {
        cache_allowed_for(connection_id, || {
            crate::enterprise::get().is_ok_and(|e| e.allows("explorer_cache"))
        })
    }

    /// The counterpart of [`Self::cache_put`]: the stored answer and when it
    /// was stored (RFC 3339). Same Enterprise rule; `None` when there is
    /// nothing, it can't be read or the connection may not use the cache.
    pub fn cache_get<T: serde::de::DeserializeOwned>(
        &self,
        connection_id: &str,
        database: &str,
        kind: &str,
        item: &str,
    ) -> Option<(T, String)> {
        let cache = self.cache.get()?;
        if !self.cache_allowed(connection_id) {
            return None;
        }
        let (json, at) = cache
            .get_with_time(connection_id, database, kind, item)
            .ok()??;
        match serde_json::from_str(&json) {
            Ok(v) => Some((v, at)),
            Err(e) => {
                // An entry from another version's shape: it refills.
                tracing::debug!("explorer cache entry unreadable: {e}");
                None
            }
        }
    }

    /// Forget the cached lineage (graphs and Power BI sources) of one
    /// connection (`None`: all), or of one of its databases. The explorer's
    /// own entries stay.
    pub fn cache_forget_lineage(&self, connection_id: Option<&str>, database: Option<&str>) {
        if let Some(cache) = self.cache.get() {
            use dbine_core::cache::kinds;
            if let Err(e) = cache.remove_kinds(
                connection_id,
                database,
                &[kinds::LINEAGE, kinds::LINEAGE_SOURCES, kinds::LINEAGE_SCAN],
            ) {
                tracing::warn!("lineage cache clear failed: {e}");
            }
        }
    }

    /// Forget a connection's cached tree (deleted, or edited).
    pub fn cache_forget(&self, connection_id: &str) {
        if let Some(cache) = self.cache.get() {
            let _ = cache.forget_connection(connection_id);
        }
    }

    /// The saved connection's config with its stored secrets filled in.
    /// Secrets that come from a command or a secret manager aren't there
    /// yet: [`Self::connect_config`] resolves them.
    pub fn resolve_config(&self, connection_id: &str) -> CommandResult<ConnectionConfig> {
        Ok(self.stored_config(connection_id)?.config)
    }

    /// What a session opens with: the stored secrets and those of the
    /// fields' sources, resolved now (crate::secret_sources).
    pub async fn connect_config(&self, connection_id: &str) -> CommandResult<ConnectionConfig> {
        Ok(self.connect_plan(connection_id, false).await?.0)
    }

    /// [`Self::connect_config`], and with `setup` the connection's "On
    /// connect" statements ready to run (confirmed here, their variables'
    /// values read; crate::on_connect). The setup's text is never in the
    /// config a driver gets.
    pub async fn connect_plan(
        &self,
        connection_id: &str,
        setup: bool,
    ) -> CommandResult<(ConnectionConfig, Option<crate::on_connect::Setup>)> {
        let mut s = self.stored_config(connection_id)?;
        let def = crate::on_connect::take(&mut s.config);
        let origin = crate::secret_sources::Origin::Saved {
            id: connection_id,
            name: &s.name,
        };
        crate::secret_sources::fill(&self.store, &mut s.config, &s.sources, &s.tokens, origin)
            .await?;
        if let Some(p) = &s.profile {
            let origin = crate::secret_sources::Origin::Saved {
                id: &p.id,
                name: &p.name,
            };
            crate::secret_sources::fill(&self.store, &mut s.config, &p.sources, &p.tokens, origin)
                .await?;
        }
        // A sample database is made the first time it opens (samples.rs).
        crate::samples::ensure(connection_id, &s.config).await?;
        // DuckDB without a repository of its own: the one in Settings.
        crate::local_duckdb::inherit_settings_extension_repository(&self.store, &mut s.config);
        let plan = match def.filter(|_| setup) {
            Some(def) => {
                crate::on_connect::prepare(
                    self,
                    connection_id,
                    &s.name,
                    &s.config,
                    def,
                    &s.sources,
                    &s.tokens,
                )
                .await?
            }
            None => None,
        };
        Ok((s.config, plan))
    }

    /// The secrets of an SSH profile (dbine_core::ssh_profiles): from the
    /// keychain (cached for the run, like a connection's), plus what was
    /// typed this run for its sources (a master password).
    pub fn profile_secrets(&self, profile_id: &str) -> CommandResult<Secrets> {
        let mut s = match self.keychain_cache.get(profile_id) {
            Some(s) => s.clone(),
            None => {
                let s = secrets::get(profile_id)?;
                self.keychain_cache
                    .insert(profile_id.to_string(), s.clone());
                s
            }
        };
        if let Some(t) = self.typed_secrets.get(profile_id) {
            s.extend(t.clone());
        }
        s.retain(|k, _| dbine_core::ssh_profiles::is_tunnel_secret(k));
        Ok(s)
    }

    /// Put the SSH profile a config's tunnel uses in it, with its stored
    /// secrets (a secret the config already has, typed in a form, wins).
    /// Returns the profile's sources to resolve, as the profile's.
    fn with_profile(&self, cfg: &mut ConnectionConfig) -> CommandResult<Option<ProfileSources>> {
        let Some(p) = self.store.resolve_ssh_profile(cfg)? else {
            return Ok(None);
        };
        let sources = dbine_core::ssh_profiles::tunnel_sources(&p.options)
            .map_err(|e| CommandError::BadRequest(e.to_string()))?;
        let mut stored = self.profile_secrets(&p.id)?;
        let tokens = crate::secret_sources::tokens_of(&stored);
        stored.retain(|k, _| {
            !k.starts_with(dbine_core::secret_sources::TOKEN_PREFIX) && !sources.contains_key(k)
        });
        apply_secrets(cfg, &stored);
        Ok(Some(ProfileSources {
            id: p.id,
            name: p.name,
            sources,
            tokens,
        }))
    }

    /// A form's config (test_connection) with its SSH profile in it, like
    /// [`Self::connect_config`] does for a saved connection; the profile's
    /// sources are resolved here, as the profile's.
    pub async fn form_with_profile(&self, cfg: &mut ConnectionConfig) -> CommandResult<()> {
        // Typed in the form for the tunnel: the profile's, not these.
        if dbine_core::ssh_profiles::profile_of(cfg).is_some() {
            cfg.options
                .retain(|k, _| !dbine_core::ssh_profiles::is_tunnel_secret(k));
        }
        if let Some(p) = self.with_profile(cfg)? {
            let origin = crate::secret_sources::Origin::Saved {
                id: &p.id,
                name: &p.name,
            };
            crate::secret_sources::fill(&self.store, cfg, &p.sources, &p.tokens, origin).await?;
        }
        Ok(())
    }

    /// The keychain items a connect of this saved connection reads, as
    /// [`Self::stored_config`] and [`Self::with_profile`] decide: its own
    /// (`true`: the connect fails without it, it saves its password) and
    /// its tunnel's SSH profile's (always needed). What runs without a
    /// window reads them first, each with a time limit, into the run's
    /// cache.
    pub fn keychain_items(&self, connection_id: &str) -> CommandResult<Vec<(String, bool)>> {
        let Some(saved) = self.store.get_connection(connection_id)? else {
            return Ok(Vec::new());
        };
        let mut cfg = saved.config.clone();
        let profile = self.store.resolve_ssh_profile(&mut cfg)?;
        let sources = dbine_core::secret_sources::take(&mut cfg)
            .map_err(|e| CommandError::BadRequest(e.to_string()))?;
        let mut items = Vec::new();
        if saved.save_password
            || profile.is_some()
            || crate::tunnels::enabled(&cfg)
            || !sources.is_empty()
            || other_secret_fields(&cfg, &sources)
        {
            items.push((connection_id.to_string(), saved.save_password));
        }
        if let Some(p) = profile {
            items.push((p.id, true));
        }
        Ok(items)
    }

    fn stored_config(&self, connection_id: &str) -> CommandResult<StoredConfig> {
        let saved = self.store.get_connection(connection_id)?.ok_or_else(|| {
            CommandError::NotFound(format!("no existe la conexión '{connection_id}'"))
        })?;
        let mut cfg = saved.config;
        // Its tunnel's SSH profile, as it is now (an edit applies on the
        // next connect), in place of the connection's own settings.
        let profile = self.with_profile(&mut cfg)?;
        // The definitions never reach the driver.
        let sources = dbine_core::secret_sources::take(&mut cfg)
            .map_err(|e| CommandError::BadRequest(e.to_string()))?;
        let typed = self.typed_secrets.get(connection_id).map(|s| s.clone());
        // The keychain holds the saved password and also what's kept
        // whether or not it is: the tunnel's secrets, Vault tokens, the
        // driver's other secret fields. A typed password with
        // `save_password` means the keychain refused: not asked again.
        let typed_password = typed.as_ref().is_some_and(|t| t.contains_key("password"));
        let wants_keychain = if saved.save_password {
            !typed_password
        } else {
            crate::tunnels::enabled(&cfg)
                || !sources.is_empty()
                || other_secret_fields(&cfg, &sources)
        };
        let mut stored = Secrets::new();
        if wants_keychain {
            match self.keychain_secrets(connection_id, &cfg, &sources) {
                Ok(s) => stored = s,
                Err(e) if typed_password || !saved.save_password => {
                    tracing::warn!(%e, "keychain read refused")
                }
                Err(e) => return Err(e),
            }
        }
        if !saved.save_password {
            stored.remove("password");
        }
        if profile.is_some() {
            // The tunnel's are the profile's (already in `cfg`).
            stored.retain(|k, _| !dbine_core::ssh_profiles::is_tunnel_secret(k));
        }
        let mut tokens = crate::secret_sources::tokens_of(&stored);
        stored.retain(|k, _| {
            !k.starts_with(dbine_core::secret_sources::TOKEN_PREFIX) && !sources.contains_key(k)
        });
        apply_secrets(&mut cfg, &stored);
        // What was typed this run: the password, and master passwords asked
        // for a field's source (tokens, never in the driver's config).
        if let Some(mut t) = typed {
            tokens.extend(crate::secret_sources::tokens_of(&t));
            t.retain(|k, _| !k.starts_with(dbine_core::secret_sources::TOKEN_PREFIX));
            apply_secrets(&mut cfg, &t);
        }
        if !typed_password && !saved.save_password && needs_password(&cfg, &sources)? {
            return Err(CommandError::PasswordRequired(None));
        }
        Ok(StoredConfig {
            name: saved.name,
            config: cfg,
            sources,
            tokens,
            profile,
        })
    }

    /// The connection's secrets from the keychain (cached for the run). When
    /// the keychain refuses (macOS asks the user, and a development build
    /// asks again after every rebuild because its signature changes), the
    /// UI is asked for the password instead of failing.
    fn keychain_secrets(
        &self,
        connection_id: &str,
        cfg: &ConnectionConfig,
        sources: &SecretSources,
    ) -> CommandResult<Secrets> {
        if let Some(s) = self.keychain_cache.get(connection_id) {
            return Ok(s.clone());
        }
        match secrets::get(connection_id) {
            Ok(s) => {
                self.keychain_cache
                    .insert(connection_id.to_string(), s.clone());
                Ok(s)
            }
            Err(e) if needs_password(cfg, sources)? => {
                tracing::warn!(%e, "keychain read refused");
                Err(CommandError::PasswordRequired(Some(format!(
                    "No se pudo leer la contraseña guardada en el llavero del sistema ({e}). \
                     Si macOS te pide acceso, se usa la contraseña de tu usuario de Mac y conviene elegir «Permitir siempre». \
                     Mientras tanto, escribí la contraseña de la base:"
                ))))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// The session under `key`, opened on `database` if missing or bound
    /// elsewhere.
    ///
    /// Single flight per key: concurrent callers (the explorer expanding
    /// several nodes while the server doesn't answer) wait for the one
    /// attempt in progress and share its session or its error, instead of
    /// stacking connects of up to 30 s each. A caller that arrives after an
    /// attempt failed starts a new one.
    pub async fn session(
        &self,
        key: &str,
        connection_id: &str,
        database: &str,
    ) -> CommandResult<Arc<SessionEntry>> {
        if let Some(e) = self.open_session_at(key, connection_id, database) {
            return Ok(e);
        }
        let asked = std::time::Instant::now();
        let gate = self.opening.entry(key.to_string()).or_default().clone();
        let mut last = gate.last_failure.lock().await;
        // Opened by the attempt we waited for.
        if let Some(e) = self.open_session_at(key, connection_id, database) {
            return Ok(e);
        }
        // Or that attempt failed: same answer, no second connect.
        if let Some((at, err)) = last.as_ref() {
            if *at >= asked {
                return Err(err.clone());
            }
        }
        match self.open_session(key, connection_id, database).await {
            Ok(entry) => {
                *last = None;
                drop(last);
                // Nobody else holds the gate: drop it (tab keys are many).
                self.opening.remove_if(key, |_, g| {
                    Arc::ptr_eq(g, &gate) && Arc::strong_count(g) <= 2
                });
                Ok(entry)
            }
            Err(e) => {
                *last = Some((std::time::Instant::now(), e.clone()));
                Err(e)
            }
        }
    }

    /// The session under `key` if it's open on that connection and database.
    fn open_session_at(
        &self,
        key: &str,
        connection_id: &str,
        database: &str,
    ) -> Option<Arc<SessionEntry>> {
        let e = self.sessions.get(key)?;
        // Where the session is now: a `USE` may have moved it.
        let now = e
            .switched_to
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        (e.connection_id == connection_id
            && now.as_deref().unwrap_or(e.database.as_str()) == database)
            .then(|| e.clone())
    }

    async fn open_session(
        &self,
        key: &str,
        connection_id: &str,
        database: &str,
    ) -> CommandResult<Arc<SessionEntry>> {
        let stop = self
            .disconnects
            .entry(connection_id.to_string())
            .or_default()
            .clone();
        let stopped = stop.notified();
        tokio::pin!(stopped);
        stopped.as_mut().enable();
        tokio::select! {
            r = self.open_session_now(key, connection_id, database) => r,
            () = &mut stopped => Err(CommandError::Cancelled),
        }
    }

    async fn open_session_now(
        &self,
        key: &str,
        connection_id: &str,
        database: &str,
    ) -> CommandResult<Arc<SessionEntry>> {
        // A test makes a server that won't take one more session.
        #[cfg(test)]
        if tests::refused(key) {
            return Err(CommandError::Connect(format!(
                "{key}: no more sessions (test)"
            )));
        }
        let (mut cfg, setup) = self.connect_plan(connection_id, true).await?;
        // The server a pin learned here belongs to (a tunnel reroutes cfg).
        let server = pin_server(&cfg);
        self.tunnels.route(Some(connection_id), &mut cfg).await?;
        let db = (!database.is_empty()).then_some(database);
        let session = open_driver_session(&cfg, db, false, setup.as_ref()).await?;
        self.keep_tls_pin(connection_id, &cfg, &server, session.as_ref());
        let entry = Arc::new(SessionEntry {
            connection_id: connection_id.to_string(),
            database: database.to_string(),
            interrupter: session.interrupter(),
            session: Mutex::new(session),
            cancel: Notify::new(),
            cancelled: Default::default(),
            autocommit: std::sync::atomic::AtomicBool::new(starts_in_autocommit(&cfg)),
            switched_to: Default::default(),
            process_id: Default::default(),
        });
        self.sessions.insert(key.to_string(), entry.clone());
        Ok(entry)
    }

    /// Run a structure read (objects, columns, the whole schema…) on the
    /// database's shared metadata session, within `limit`. A catalog query
    /// blocked on the server (a lock held by a long transaction or DDL) would
    /// otherwise hang forever and queue every explorer call behind it: on
    /// timeout the query is interrupted, the session dropped (the next call
    /// opens a fresh one) and the error says what happened.
    ///
    /// Waiting for the session while another read holds it (a schema compare
    /// of a big database, a dependents scan) doesn't count toward `limit` and
    /// never interrupts that read: it has its own ceiling, also `limit`, after
    /// which this call gives up alone ("busy"). A read that fails because the
    /// connection broke drops the session too.
    pub async fn meta_read<T, F>(
        &self,
        connection_id: &str,
        database: &str,
        limit: std::time::Duration,
        f: F,
    ) -> CommandResult<T>
    where
        F: for<'a> FnOnce(
            &'a mut Box<dyn Session>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = dbine_driver::Result<T>> + Send + 'a>,
        >,
    {
        self.meta_read_on(Lane::Default, connection_id, database, limit, f)
            .await
    }

    /// `meta_read` on one of the database's lanes (see [`Lane`]): each lane
    /// queues only its own reads, and the long lane only once all of its
    /// sessions are busy.
    pub async fn meta_read_on<T, F>(
        &self,
        lane: Lane,
        connection_id: &str,
        database: &str,
        limit: std::time::Duration,
        f: F,
    ) -> CommandResult<T>
    where
        F: for<'a> FnOnce(
            &'a mut Box<dyn Session>,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = dbine_driver::Result<T>> + Send + 'a>,
        >,
    {
        // The lane's sessions up to the first free one: those already open,
        // then a new one while the lane may hold more. One that can't be
        // opened (the server's or the company's limit on sessions) leaves the
        // read waiting for those that are.
        let mut slots: Vec<(String, Arc<SessionEntry>)> = Vec::new();
        for slot in 0..lane.sessions() {
            let key = meta_slot_key(connection_id, database, lane, slot);
            let entry = match self.session(&key, connection_id, database).await {
                Ok(e) => e,
                Err(e) if slots.is_empty() || matches!(e, CommandError::Cancelled) => {
                    return Err(e)
                }
                Err(e) => {
                    tracing::debug!(
                        "no more {lane:?} sessions for {connection_id}/{database}: {e}"
                    );
                    break;
                }
            };
            let free = entry.session.try_lock().is_ok();
            slots.push((key, entry));
            if free {
                break;
            }
        }
        let on = if database.is_empty() {
            String::new()
        } else {
            format!(" de «{database}»")
        };
        // The free one, else whichever frees first.
        let waits = slots
            .iter()
            .enumerate()
            .map(|(i, (_, e))| Box::pin(async move { (i, e.session.lock().await) }));
        let Ok(((i, mut s), _, others)) =
            tokio::time::timeout(limit, futures_util::future::select_all(waits)).await
        else {
            return Err(CommandError::Busy(format!(
                "la conexión sigue ocupada leyendo la estructura{on} (por ejemplo, una comparación de esquemas en curso); volvé a intentar en un momento."
            )));
        };
        // Out of the other sessions' queues.
        drop(others);
        let (key, entry) = slots[i].clone();
        match tokio::time::timeout(limit, f(&mut s)).await {
            Ok(Err(
                e @ (dbine_driver::Error::Connect(_)
                | dbine_driver::Error::ConnectFailed(_)
                | dbine_driver::Error::Io(_)),
            )) => {
                drop(s);
                self.sessions
                    .remove_if(&key, |_, held| Arc::ptr_eq(held, &entry));
                self.recheck_tunnel(connection_id);
                Err(e.into())
            }
            Ok(r) => Ok(r?),
            Err(_) => {
                if let Some(i) = &entry.interrupter {
                    i();
                }
                entry.cancel.notify_waiters();
                drop(s);
                self.sessions.remove_if(&key, |_, e| Arc::ptr_eq(e, &entry));
                Err(CommandError::Busy(format!(
                    "el servidor no respondió en {} s leyendo la estructura{on}. Puede estar bloqueado por una transacción o un cambio de estructura en curso; se canceló la consulta, volvé a intentar.",
                    limit.as_secs(),
                )))
            }
        }
    }

    /// A session of its own for a long job (export, script, import), under
    /// `key` so `cancel_query` reaches it. `read_only` forces read-only
    /// whatever the connection says.
    pub async fn dedicated_session(
        &self,
        key: &str,
        connection_id: &str,
        database: &str,
        read_only: bool,
    ) -> CommandResult<Arc<SessionEntry>> {
        let (mut cfg, setup) = self.connect_plan(connection_id, true).await?;
        cfg.read_only |= read_only;
        // The server a pin learned here belongs to (a tunnel reroutes cfg).
        let server = pin_server(&cfg);
        self.tunnels.route(Some(connection_id), &mut cfg).await?;
        let db = (!database.is_empty()).then_some(database);
        let session = open_driver_session(&cfg, db, true, setup.as_ref()).await?;
        self.keep_tls_pin(connection_id, &cfg, &server, session.as_ref());
        let entry = Arc::new(SessionEntry {
            connection_id: connection_id.to_string(),
            database: database.to_string(),
            interrupter: session.interrupter(),
            session: Mutex::new(session),
            cancel: Notify::new(),
            cancelled: Default::default(),
            autocommit: std::sync::atomic::AtomicBool::new(starts_in_autocommit(&cfg)),
            switched_to: Default::default(),
            process_id: Default::default(),
        });
        self.sessions.insert(key.to_string(), entry.clone());
        Ok(entry)
    }

    /// A connection that doesn't verify the server's certificate and had
    /// none pinned: the one this first session accepted is saved
    /// (`dbine_driver::TLS_PIN`), so the next connections accept only it.
    /// The fingerprint is public (not a secret); it's logged as such.
    fn keep_tls_pin(
        &self,
        connection_id: &str,
        cfg: &ConnectionConfig,
        server: &PinServer,
        session: &dyn Session,
    ) {
        if cfg.option(dbine_driver::TLS_PIN).is_some() {
            return;
        }
        let Some(pin) = session.tls_pin_seen() else {
            return;
        };
        // Compare-and-set: only while the stored connection still has no
        // pin (another first session, or the user, may have set one) and
        // points at the server this session connected to.
        let same_server = |c: &ConnectionConfig| {
            c.option(dbine_driver::TLS_PIN).is_none() && pin_server(c) == *server
        };
        match self.store.set_connection_option_if(
            connection_id,
            dbine_driver::TLS_PIN,
            Some(&pin),
            same_server,
        ) {
            Ok(true) => tracing::info!(connection_id, pin, "pinned the server's TLS certificate"),
            Ok(false) => {}
            Err(e) => tracing::warn!(connection_id, %e, "couldn't save the TLS certificate pin"),
        }
    }

    /// A session of the connection broke: its tunnel, if it has one and it
    /// no longer reaches the server, is closed in the background (see
    /// `Tunnels::recheck`).
    pub fn recheck_tunnel(&self, connection_id: &str) {
        let tunnels = self.tunnels.clone();
        let id = connection_id.to_string();
        tokio::spawn(async move { tunnels.recheck(&id).await });
    }

    /// DBine Enterprise's access ended: every session, tunnel, secret typed
    /// or read, cached tree and kept list of the company's connections (`ent-…`
    /// ids, plus `extra`) goes from memory and from the explorer cache.
    /// Returns the ids it dealt with.
    pub fn forget_company_memory(&self, extra: &[String]) -> Vec<String> {
        let mut ids: Vec<String> = extra.to_vec();
        ids.extend(
            self.sessions
                .iter()
                .map(|e| e.connection_id.clone())
                .filter(|c| c.starts_with("ent-")),
        );
        ids.extend(
            self.typed_secrets
                .iter()
                .map(|e| e.key().clone())
                .filter(|c| c.starts_with("ent-")),
        );
        ids.extend(
            self.keychain_cache
                .iter()
                .map(|e| e.key().clone())
                .filter(|c| c.starts_with("ent-")),
        );
        ids.sort();
        ids.dedup();
        for id in &ids {
            self.close_connection_sessions(id);
            self.typed_secrets.remove(id);
            self.keychain_cache.remove(id);
        }
        if let Some(cache) = self.cache.get() {
            let _ = cache.forget_prefix("ent-");
            for id in &ids {
                let _ = cache.forget_connection(id);
            }
        }
        ids
    }

    /// One company connection lost as a whole (its access was taken away,
    /// the person keeps the rest): its sessions, tunnels, typed and
    /// keychain-read secrets and cached tree go from memory; every other
    /// connection stays.
    pub fn forget_connection_memory(&self, id: &str) {
        self.close_connection_sessions(id);
        self.typed_secrets.remove(id);
        self.keychain_cache.remove(id);
        if let Some(cache) = self.cache.get() {
            let _ = cache.forget_connection(id);
        }
    }

    /// Some databases of a company connection lost (`named`, and every one
    /// not in `keep` when given): the sessions on them close (and the ones
    /// whose database isn't known), and their kept object lists go. The
    /// connection and its other databases stay.
    pub fn forget_database_memory(&self, id: &str, named: &[String], keep: Option<&[String]>) {
        use crate::enterprise::purge::database_goes;
        self.functions.forget_connection(id);
        self.sessions.retain(|_, e| {
            if e.connection_id != id {
                return true;
            }
            let switched = e.switched_to.lock().ok().and_then(|s| s.clone());
            let goes = database_goes(&e.database, named, keep)
                || switched.is_some_and(|d| database_goes(&d, named, keep));
            if goes {
                e.cancel.notify_waiters();
            }
            !goes
        });
        let prefix = meta_key(id, "");
        self.object_lists.retain(|k, _| {
            k.strip_prefix(&prefix)
                .is_none_or(|db| !database_goes(db, named, keep))
        });
        if let Some(app) = APP.get() {
            use tauri::Emitter;
            let _ = app.emit(
                "state-changed",
                serde_json::json!({ "kind": "sessions-closed", "id": null, "connection_id": id, "database": null }),
            );
        }
    }

    /// Drop every session of a connection (disconnect, edit, delete). Every
    /// window hears it (`state-changed`, kind `sessions-closed`): a tab of
    /// another window on that connection is now disconnected too.
    pub fn close_connection_sessions(&self, connection_id: &str) {
        // Resolved secrets of its sources: the next connect asks again.
        crate::secret_sources::forget_cached(connection_id);
        // Vault's database credentials: their leases are revoked.
        crate::secret_sources::release_leases(connection_id);
        // Its function catalogs: read again on the next session (another
        // server version, other extensions, the edited connection's server).
        self.functions.forget_connection(connection_id);
        self.sessions.retain(|_, e| {
            let keep = e.connection_id != connection_id;
            if !keep {
                e.cancel.notify_waiters();
            }
            keep
        });
        self.tunnels.close(connection_id);
        // Its kept object lists: the next connect reads them again.
        let prefix = meta_key(connection_id, "");
        self.object_lists.retain(|k, _| !k.starts_with(&prefix));
        // A session still opening gives up (see `open_session`).
        if let Some(stop) = self.disconnects.get(connection_id) {
            stop.notify_waiters();
        }
        if let Some(app) = APP.get() {
            use tauri::Emitter;
            let _ = app.emit(
                "state-changed",
                serde_json::json!({ "kind": "sessions-closed", "id": null, "connection_id": connection_id, "database": null }),
            );
        }
    }
}

/// Whether to ask for the password before connecting: the driver has a
/// password field that applies to this connection (not with a sign-in
/// that takes none, like a cloud token or Entra ID) and the connection
/// names a user.
/// A password that comes from a command or a secret manager isn't asked.
fn needs_password(cfg: &ConnectionConfig, sources: &SecretSources) -> CommandResult<bool> {
    if sources.contains_key("password") {
        return Ok(false);
    }
    let info = driver_info(&cfg.driver)?;
    Ok(password_applies(&info.fields, cfg)
        && cfg.username.as_deref().is_some_and(|u| !u.is_empty()))
}

/// The password field is there and its `when` holds (the controlling
/// option as saved, or that field's default).
fn password_applies(fields: &[dbine_driver::Field], cfg: &ConnectionConfig) -> bool {
    field_applies(fields, cfg, "password")
}

/// The field `key` is there and its `when` holds, and so does the `when`
/// of the field it depends on (the controlling option as saved, or that
/// field's default), as the connection form shows it.
pub fn field_applies(fields: &[dbine_driver::Field], cfg: &ConnectionConfig, key: &str) -> bool {
    let mut key = key;
    for _ in 0..8 {
        let Some(f) = fields.iter().find(|f| f.key == key) else {
            return false;
        };
        let Some(when) = &f.when else { return true };
        let value = cfg
            .option(when.key)
            .or_else(|| fields.iter().find(|c| c.key == when.key).map(|c| c.default))
            .unwrap_or("");
        if !when.values.contains(&value) {
            return false;
        }
        key = when.key;
    }
    true
}

/// The server a certificate pin belongs to: driver, host and port as the
/// connection is saved (before any SSH tunnel reroutes them).
type PinServer = (String, String, u16);

fn pin_server(c: &ConnectionConfig) -> PinServer {
    (c.driver.clone(), c.host.trim().to_string(), c.port)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_company_rule_only_binds_enterprise_connections() {
        use super::cache_allowed_for;
        assert!(cache_allowed_for("abc", || panic!("not asked")));
        assert!(cache_allowed_for("ent-1", || true));
        assert!(!cache_allowed_for("ent-1", || false));
    }

    use super::*;
    use dbine_driver::{Field, FieldKind};

    #[tokio::test]
    async fn a_duckdb_connection_opens_with_the_extension_repository_in_settings() {
        use crate::local_duckdb::{CONNECTION_EXTENSION_REPOSITORY, EXTENSION_REPOSITORY_SETTING};
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        let save = |id: &str, own: Option<&str>| {
            let mut config = ConnectionConfig {
                driver: "duckdb".into(),
                host: ":memory:".into(),
                ..Default::default()
            };
            if let Some(v) = own {
                config
                    .options
                    .insert(CONNECTION_EXTENSION_REPOSITORY.into(), v.into());
            }
            state
                .store
                .save_connection(&dbine_core::SavedConnection {
                    id: id.into(),
                    name: id.into(),
                    color: None,
                    config,
                    save_password: false,
                    folder_id: None,
                    tags: vec![],
                    mcp_level: None,
                    updated_at: String::new(),
                })
                .unwrap();
        };
        save("plain", None);
        save("own", Some("/srv/own"));
        let repo = |cfg: ConnectionConfig| {
            cfg.option(CONNECTION_EXTENSION_REPOSITORY)
                .map(str::to_string)
        };
        assert_eq!(repo(state.connect_config("plain").await.unwrap()), None);
        state
            .store
            .set_setting(
                EXTENSION_REPOSITORY_SETTING,
                Some(&serde_json::json!("https://m.example.com")),
            )
            .unwrap();
        assert_eq!(
            repo(state.connect_config("plain").await.unwrap()).as_deref(),
            Some("https://m.example.com")
        );
        assert_eq!(
            repo(state.connect_config("own").await.unwrap()).as_deref(),
            Some("/srv/own")
        );
        // Only the session's config: the saved connection keeps none.
        let saved = state.store.get_connection("plain").unwrap().unwrap();
        assert_eq!(saved.config.option(CONNECTION_EXTENSION_REPOSITORY), None);
    }

    #[test]
    fn the_password_is_asked_only_where_it_applies() {
        let fields = vec![
            Field::new(
                "auth",
                "Autenticación",
                FieldKind::Select(vec![("password", "p"), ("aws_iam", "a")]),
            )
            .default_value("password"),
            Field::password().when("auth", &["password"]),
        ];
        let mut cfg = ConnectionConfig::default();
        assert!(
            password_applies(&fields, &cfg),
            "the default sign-in takes a password"
        );
        cfg.options.insert("auth".into(), "aws_iam".into());
        assert!(!password_applies(&fields, &cfg));
        cfg.options.insert("auth".into(), "password".into());
        assert!(password_applies(&fields, &cfg));
        assert!(password_applies(&[Field::password()], &cfg));
        assert!(!password_applies(&[Field::host()], &cfg));
    }

    /// Session keys a test's server won't open (`open_session_now`).
    static REFUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn refused(key: &str) -> bool {
        REFUSED.lock().unwrap().iter().any(|k| k == key)
    }

    /// A state with the SQLite connection `id` (one table, `t`), and the folder to remove after.
    fn lanes_state(id: &str) -> (Arc<AppState>, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "dbine-lanes-{id}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("t.sqlite");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch("CREATE TABLE t (id INTEGER)")
            .unwrap();
        let state = Arc::new(AppState::new(StateStore::open_in_memory().unwrap()));
        state
            .store
            .save_connection(&dbine_core::SavedConnection {
                id: id.into(),
                name: id.into(),
                color: None,
                config: ConnectionConfig {
                    driver: "sqlite".into(),
                    host: file.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: vec![],
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        (state, dir)
    }

    /// A long read on `id` that holds its session until released: (held, release, the read).
    fn hold_long(
        state: Arc<AppState>,
        id: &'static str,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<CommandResult<()>>,
    ) {
        let (held_tx, held_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let read = tokio::spawn(async move {
            state
                .meta_read_on(
                    Lane::Long,
                    id,
                    "",
                    std::time::Duration::from_secs(30),
                    move |_s| {
                        Box::pin(async move {
                            let _ = held_tx.send(());
                            let _ = release_rx.await;
                            Ok(())
                        })
                    },
                )
                .await
        });
        (held_rx, release_tx, read)
    }

    /// When the server (or the company's limit per person) won't open another session, a long read
    /// waits for the ones open instead of failing: it gives up "busy" only after its limit, and runs
    /// as soon as one frees.
    #[tokio::test]
    async fn a_long_read_waits_for_the_open_sessions_when_another_cannot_open() {
        use std::time::Duration;
        let id = "lanes-refused";
        let (state, dir) = lanes_state(id);
        let (held, release, first) = hold_long(state.clone(), id);
        held.await.unwrap();
        REFUSED
            .lock()
            .unwrap()
            .push(meta_slot_key(id, "", Lane::Long, 1));
        let queued = state
            .meta_read_on(Lane::Long, id, "", Duration::from_millis(200), |s| {
                Box::pin(s.list_objects())
            })
            .await;
        assert!(
            matches!(queued, Err(CommandError::Busy(_))),
            "it waited, not failed with the open's error: {queued:?}"
        );
        let waiting = {
            let state = state.clone();
            tokio::spawn(async move {
                state
                    .meta_read_on(Lane::Long, id, "", Duration::from_secs(10), |s| {
                        Box::pin(s.list_objects())
                    })
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        release.send(()).unwrap();
        first.await.unwrap().unwrap();
        let objects = waiting.await.unwrap().unwrap();
        assert!(objects.iter().any(|o| o.name == "t"), "{objects:?}");
        assert_eq!(state.sessions.len(), 1, "only the session that could open");
        REFUSED.lock().unwrap().clear();
        state.close_connection_sessions(id);
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A long read (a schema compare, the background lineage precompute)
    /// holding its lane doesn't queue the tree, nor another long read: that
    /// one opens another session of the long lane and runs side by side. Only
    /// with all the long lane's sessions busy does a long read wait (and give
    /// up "busy"). Disconnecting drops every lane.
    #[tokio::test]
    async fn a_long_read_queues_neither_the_tree_nor_another_long_read() {
        use std::time::Duration;
        let (state, dir) = lanes_state("lanes");
        let hold = |state: Arc<AppState>| hold_long(state, "lanes");
        let (held, release, first) = hold(state.clone());
        held.await.unwrap();
        let objects = state
            .meta_read_on(Lane::Tree, "lanes", "", Duration::from_secs(5), |s| {
                Box::pin(s.list_objects())
            })
            .await
            .unwrap();
        assert!(objects.iter().any(|o| o.name == "t"), "{objects:?}");
        // The lineage the user opens while the precompute reads: at once.
        let beside = state
            .meta_read_on(Lane::Long, "lanes", "", Duration::from_millis(200), |s| {
                Box::pin(s.list_objects())
            })
            .await;
        assert!(
            beside
                .as_ref()
                .is_ok_and(|o| o.iter().any(|o| o.name == "t")),
            "a second long read runs beside the first: {beside:?}"
        );
        let mut held_reads = vec![(release, first)];
        for _ in 1..LONG_SESSIONS {
            let (held, release, read) = hold(state.clone());
            held.await.unwrap();
            held_reads.push((release, read));
        }
        let queued = state
            .meta_read_on(Lane::Long, "lanes", "", Duration::from_millis(200), |s| {
                Box::pin(s.list_objects())
            })
            .await;
        assert!(
            matches!(queued, Err(CommandError::Busy(_))),
            "with every long session busy a long read waits: {queued:?}"
        );
        for (release, read) in held_reads {
            release.send(()).unwrap();
            read.await.unwrap().unwrap();
        }
        assert_eq!(
            state.sessions.len(),
            1 + LONG_SESSIONS,
            "the tree's session and the long lane's"
        );
        state.close_connection_sessions("lanes");
        assert!(state.sessions.is_empty(), "disconnect drops every lane");
        std::fs::remove_dir_all(&dir).ok();
    }
}
