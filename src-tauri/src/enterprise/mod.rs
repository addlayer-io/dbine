//! Signed in to DBine Enterprise: the company's connections, ready to use.
//!
//! The user signs in once with the company's SSO (`signin.rs`). DBine then
//! gets the connections and profiles it may list (`sync`), keeps one managed
//! connection row per profile the user has access to (dbine_core's
//! `set_managed_connections`: never in backups, sync, MCP or the phone),
//! and opens their sessions through the gateway (`gateway.rs`), which holds
//! the servers and the accounts: DBine never sees them. A WebSocket tells it
//! what changes (`events.rs`): decisions, grants given, revoked or ending,
//! sessions draining or ended. The token lives in the system keychain.

pub mod channel;
mod events;
mod gateway;
pub mod purge;
mod resolve;
mod signin;

use crate::error::{CommandError, CommandResult};
use chrono::{DateTime, Utc};
use dbine_core::{SavedConnection, StateStore};
use dbine_driver::ConnectionConfig;
use purge::Why;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

pub use gateway::open_session;
#[allow(unused_imports)] // wired by get_cross_lineage
pub use resolve::{driver_of_system, resolve_source, resolve_sources, SourceRequest};

fn gateway_tls() -> Arc<rustls::ClientConfig> {
    gateway::tls()
}

/// The option a managed connection carries: the profile the gateway opens.
pub const PROFILE_OPTION: &str = "dbine.gateway.profile";
/// The company connection it belongs to, and its profile's name (for the UI).
pub const CONNECTION_OPTION: &str = "dbine.enterprise.connection";
pub const PROFILE_NAME_OPTION: &str = "dbine.enterprise.profile";
/// The databases the person may use of a managed connection, as a JSON list
/// (absent: all of them). Kept in the row so the next sync can tell what was
/// taken away, also after a restart.
pub const DATABASES_OPTION: &str = "dbine.enterprise.databases";

/// Where the server and who signed in are kept (a machine-local setting,
/// never backed up); the token is in the keychain under [`KEYCHAIN_KEY`].
const SETTING: &str = "local.enterprise";
const KEYCHAIN_KEY: &str = "dbine-enterprise-session";

/// Renew the token when it has less than this left.
const RENEW_BEFORE_DAYS: i64 = 2;

/// What DBine Enterprise's server and gateway may answer, in Spanish like
/// every backend message: listed here so the UI's catalog translates them
/// (scripts/i18n/extract_backend.py).
#[allow(dead_code)]
const SERVER_MESSAGES: &[&str] = &[
    "esta conexión no pasa por DBine Bastion",
    "no tenés acceso a esta conexión: pedilo desde DBine Enterprise",
    "tu acceso a esta conexión terminó o fue revocado",
    "tu acceso a esta conexión terminó: lo que estaba corriendo puede terminar, pero no se aceptan sentencias nuevas",
    "tu perfil de acceso a esta conexión es de solo lectura",
    "no tenés acceso a la base de datos «{}»",
    "la sesión no existe",
    "la conexión no está disponible en DBine Bastion",
    "DBine Bastion no permite «{}»",
    "ya hay un pedido tuyo de ese perfil esperando una decisión",
    "una extensión necesita una justificación",
    "no hay un acceso a ese perfil para extender",
    "ese acceso no vence",
    "la fecha hasta la que se pide el acceso ya pasó",
    "el acceso se pide por 1 a {} horas",
    "un pedido necesita un motivo",
    "el pedido ya fue decidido",
    "el pedido no existe",
    "el perfil no existe",
    "nadie aprueba su propio pedido",
    "ya tenés {} sesiones abiertas con este perfil: cerrá alguna para abrir otra",
    "tu perfil permite sacar hasta {} filas por consulta: la exportación se detuvo",
    "esta conexión tiene una configuración al conectar, pero su motor no mantiene una sesión entre sentencias: pedile a quien administra DBine Enterprise que la quite",
];

/// Whether a connection is one of the company's.
pub fn is_managed(cfg: &ConnectionConfig) -> bool {
    cfg.option(PROFILE_OPTION).is_some()
}

/// The company's connections are changed only by DBine Enterprise.
pub fn refuse_if_managed(store: &StateStore, id: &str) -> CommandResult<()> {
    if store.is_managed_connection(id)? {
        return Err(CommandError::BadRequest(
            "las conexiones de DBine Enterprise las administra la empresa: no se cambian desde acá"
                .into(),
        ));
    }
    Ok(())
}

/// The company decides whether the AI may read its connections
/// (`allow_ai`): every path that sends a connection's content to a model
/// (the assistant, the optimizer, the compares' AI) asks here first.
/// An `ent-` id without its row (purged: the access ended) is refused too:
/// its SQL and errors can still be on screen.
pub fn refuse_ai_if_not_allowed(store: &StateStore, id: &str) -> CommandResult<()> {
    let managed = store.is_managed_connection(id)?;
    let company = managed || id.starts_with(dbine_core::purge::COMPANY_PREFIX);
    if company && !(managed && get().is_ok_and(|e| e.allows("allow_ai"))) {
        return Err(CommandError::BadRequest(
            "la empresa no permite usar el asistente de IA con sus conexiones".into(),
        ));
    }
    Ok(())
}

/// A schema read from a file (a snapshot, a scripts folder or either at a
/// git revision): `managed` when the file says it was taken from one of the
/// company's connections, `file_side` when any side is a file at all. The
/// file's own word can be edited away, so while a signed-in profile forbids
/// the AI, every file side is treated as the company's.
pub fn refuse_ai_for_company_snapshot(managed: bool, file_side: bool) -> CommandResult<()> {
    refuse_ai_for_files_in(managed, file_side, ai_session())
}

/// DBine Enterprise here, as (signed in, the company allows the AI); `None`
/// before it starts.
pub(crate) fn ai_session() -> Option<(bool, bool)> {
    get().ok().map(|e| ai_view(&e.status))
}

/// (signed in, the company allows the AI) under ONE lock of the status. The
/// two used to be read in one expression, `(lock().signed_in, allows(..))`:
/// the first guard lived to the end of the expression and `allows` locked
/// again, so the thread waited for itself and every AI chat (and anything
/// else that reads the status) hung.
fn ai_view(status: &Mutex<Status>) -> (bool, bool) {
    let st = status.lock().unwrap();
    (st.signed_in, st.allows("allow_ai"))
}

/// [`refuse_ai_for_company_snapshot`] with the session given.
pub(crate) fn refuse_ai_for_files_in(
    managed: bool,
    file_side: bool,
    session: Option<(bool, bool)>,
) -> CommandResult<()> {
    if ai_refused_for_files(managed, file_side, session) {
        return Err(CommandError::BadRequest(
            "la empresa no permite usar el asistente de IA con sus conexiones".into(),
        ));
    }
    Ok(())
}

/// [`refuse_ai_for_company_snapshot`]'s rule. `session`: DBine Enterprise
/// here, as (signed in, the company allows the AI).
pub(crate) fn ai_refused_for_files(
    managed: bool,
    file_side: bool,
    session: Option<(bool, bool)>,
) -> bool {
    let allowed = session.is_some_and(|(_, allows)| allows);
    let profile_forbids = session.is_some_and(|(signed_in, allows)| signed_in && !allows);
    (managed && !allowed) || (file_side && profile_forbids)
}

/// The managed connection's id for a profile.
pub fn connection_id(profile_id: &str) -> String {
    format!("ent-{profile_id}")
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Saved {
    server: String,
    email: String,
    name: String,
    organization: String,
    /// The last event DBine has seen: the stream resumes after it.
    last_event: i64,
    /// Where DBine Bastion is, and its key, pinned at the first sync after
    /// signing in: a Bastion answering with another key is refused.
    #[serde(default)]
    bastion_url: String,
    #[serde(default)]
    bastion_key: String,
    /// The last time the server confirmed this access (a sync that
    /// answered): the offline grace counts from here (`purge::OFFLINE_GRACE`).
    #[serde(default)]
    validated_at: Option<DateTime<Utc>>,
}

/// This computer's key for the end-to-end channel (private, public), kept in
/// the keychain: DBine Enterprise binds the token to its public half.
const DEVICE_KEY: &str = "dbine-enterprise-device";

#[derive(Serialize, Deserialize)]
struct DeviceKey {
    private: String,
    public: String,
}

pub(crate) fn device_key() -> CommandResult<(Vec<u8>, Vec<u8>)> {
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    if let Some(k) = dbine_core::secrets::get_raw(DEVICE_KEY)?
        .and_then(|j| serde_json::from_str::<DeviceKey>(&j).ok())
    {
        if let (Ok(p), Ok(q)) = (b64.decode(&k.private), b64.decode(&k.public)) {
            return Ok((p, q));
        }
    }
    let (private, public) = channel::keypair();
    let j = serde_json::to_string(&DeviceKey {
        private: b64.encode(&private),
        public: b64.encode(&public),
    })
    .map_err(|e| CommandError::Internal(e.to_string()))?;
    dbine_core::secrets::set_raw(DEVICE_KEY, &j)?;
    Ok((private, public))
}

/// What this computer calls itself, for the console's list of computers.
fn device_name() -> String {
    hostname::get()
        .ok()
        .and_then(|h| h.into_string().ok())
        .map(|h| h.trim_end_matches(".local").to_string())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("DBine ({})", std::env::consts::OS))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Token {
    token: String,
    expires_at: DateTime<Utc>,
}

/// What DBine Enterprise says DBine may list: as the server sends it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub organization: String,
    pub settings: Value,
    pub connections: Vec<CatalogConnection>,
    pub last_event: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogConnection {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub package: String,
    /// When it may be used (null: at any time). The server's rule: DBine
    /// only shows it and offers to ask for access outside it.
    #[serde(default)]
    pub schedule: Option<serde_json::Value>,
    #[serde(default = "yes")]
    pub within_hours: bool,
    pub profiles: Vec<CatalogProfile>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogProfile {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub read_only: bool,
    /// The company marked it production: its connection gets the `prod`
    /// tag (PROD on its tabs, a confirmation before changes). Absent from
    /// an older console: false.
    #[serde(default)]
    pub production: bool,
    /// `{databases, until}`; null without access.
    pub access: Option<Value>,
    pub pending_request: Option<Value>,
}

/// What the UI shows: signed in or not, the company's catalog and whether
/// DBine Enterprise answers.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Status {
    pub signed_in: bool,
    pub server: String,
    pub email: String,
    pub name: String,
    pub organization: String,
    /// The last sync reached the server.
    pub online: bool,
    /// Why it didn't, in that case.
    pub error: Option<String>,
    pub catalog: Option<Catalog>,
}

impl Status {
    /// A setting the company's catalog turns on (false without a catalog).
    fn allows(&self, what: &str) -> bool {
        self.catalog
            .as_ref()
            .and_then(|c| c.settings[what].as_bool())
            .unwrap_or(false)
    }
}

pub struct Enterprise {
    app: AppHandle,
    store: Arc<StateStore>,
    /// Built on first use: without a sign-in, starting the app doesn't pay for it.
    http: std::sync::OnceLock<reqwest::Client>,
    saved: Mutex<Option<Saved>>,
    token: Mutex<Option<Token>>,
    status: Mutex<Status>,
    /// The events stream; replaced on sign-in, stopped on sign-out.
    events: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    /// The access check (every minute with a company session open, every ten
    /// minutes otherwise); stopped with the events stream.
    watch: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
    /// A sign-in waiting in the browser; sending cancels it.
    cancel_sign_in: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    /// Signed out here: the browser still has the identity provider's session,
    /// so the next sign-in asks who it is instead of reusing it.
    signed_out: std::sync::atomic::AtomicBool,
}

static ENTERPRISE: OnceLock<Arc<Enterprise>> = OnceLock::new();

/// Starts at app start: resumes a sign-in kept from before.
pub fn init(app: AppHandle, store: Arc<StateStore>) {
    let saved: Option<Saved> = store
        .get_setting(SETTING)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok());
    let token: Option<Token> = saved.as_ref().and_then(|_| {
        dbine_core::secrets::get_raw(KEYCHAIN_KEY)
            .ok()
            .flatten()
            .and_then(|j| serde_json::from_str(&j).ok())
    });
    let e = Arc::new(Enterprise {
        app,
        store,
        http: std::sync::OnceLock::new(),
        saved: Mutex::new(saved.clone()),
        token: Mutex::new(token.clone()),
        status: Mutex::new(Status::default()),
        events: Mutex::new(None),
        watch: Mutex::new(None),
        cancel_sign_in: Mutex::new(None),
        signed_out: std::sync::atomic::AtomicBool::new(false),
    });
    let _ = ENTERPRISE.set(e.clone());
    e.refresh_status_fields();
    if saved.is_some() && token.is_some() {
        tauri::async_runtime::spawn(async move {
            // Validate before anything uses the company's connections: a
            // revoked access purges here (`sync` → `end_access`); a server
            // that can't be reached keeps the data only for the grace.
            if e.sync().await.is_err() && e.token.lock().unwrap().is_some() {
                e.enforce_grace().await;
            }
            e.start_events();
        });
    } else {
        // Company data from a session that ended without signing out (or
        // whose token is gone): the cheap stores always, everything when
        // there are managed rows.
        let state = crate::state::app_state();
        if e.store
            .list_managed_connections()
            .is_ok_and(|rows| !rows.is_empty())
        {
            tauri::async_runtime::spawn(async move {
                e.end_access(Why::Leftovers).await;
            });
        } else if !purge::purge_stores(&e.store, state.as_ref().and_then(|s| s.cache.get()))
            .is_empty()
        {
            // No event here: the window takes it when it starts.
            purge::record_loss(&e.store, true, &[], &[]);
        }
    }
}

impl Enterprise {
    fn http(&self) -> &reqwest::Client {
        self.http.get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap_or_default()
        })
    }
}

pub fn get() -> CommandResult<Arc<Enterprise>> {
    ENTERPRISE
        .get()
        .cloned()
        .ok_or_else(|| CommandError::Internal("DBine Enterprise no está listo".into()))
}

/// `https://…` without a trailing slash; plain http only to this machine.
fn normalize_server(input: &str) -> CommandResult<String> {
    let s = input.trim().trim_end_matches('/');
    let with_scheme = if s.contains("://") {
        s.to_string()
    } else {
        format!("https://{s}")
    };
    let u = url::Url::parse(&with_scheme)
        .map_err(|_| CommandError::BadRequest("la dirección del servidor no es válida".into()))?;
    let local = matches!(
        u.host_str(),
        Some("localhost") | Some("127.0.0.1") | Some("[::1]")
    );
    match u.scheme() {
        "https" => {}
        "http" if local => {}
        _ => {
            return Err(CommandError::BadRequest(
                "DBine Enterprise se usa por https".into(),
            ))
        }
    }
    if u.host_str().is_none() {
        return Err(CommandError::BadRequest(
            "la dirección del servidor no es válida".into(),
        ));
    }
    Ok(with_scheme)
}

impl Enterprise {
    fn server(&self) -> Option<String> {
        self.saved
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.server.clone())
    }

    /// DBine Bastion's address and pinned key (base64).
    fn bastion(&self) -> Option<(String, String)> {
        self.saved
            .lock()
            .unwrap()
            .as_ref()
            .filter(|s| !s.bastion_url.is_empty() && !s.bastion_key.is_empty())
            .map(|s| (s.bastion_url.clone(), s.bastion_key.clone()))
    }

    fn refresh_status_fields(&self) {
        let saved = self.saved.lock().unwrap().clone();
        let signed_in = saved.is_some() && self.token.lock().unwrap().is_some();
        let mut st = self.status.lock().unwrap();
        st.signed_in = signed_in;
        if let Some(s) = saved {
            st.server = s.server;
            st.email = s.email;
            st.name = s.name;
            if !s.organization.is_empty() {
                st.organization = s.organization;
            }
        } else {
            *st = Status::default();
        }
    }

    pub fn status(&self) -> Status {
        self.status.lock().unwrap().clone()
    }

    fn emit_status(&self) {
        let _ = self.app.emit("enterprise-status", self.status());
    }

    fn persist(&self) {
        let saved = self.saved.lock().unwrap().clone();
        let v = saved.map(|s| serde_json::to_value(s).unwrap_or(Value::Null));
        if let Err(e) = self.store.set_setting(SETTING, v.as_ref()) {
            tracing::warn!("saving the DBine Enterprise sign-in: {e}");
        }
    }

    fn keep_token(&self, t: Option<Token>) {
        match &t {
            Some(t) => {
                if let Ok(j) = serde_json::to_string(t) {
                    if let Err(e) = dbine_core::secrets::set_raw(KEYCHAIN_KEY, &j) {
                        tracing::warn!("keeping the DBine Enterprise token: {e}");
                    }
                }
            }
            None => {
                let _ = dbine_core::secrets::delete_raw(KEYCHAIN_KEY);
            }
        }
        *self.token.lock().unwrap() = t;
    }

    /// The bearer token, renewed first when it's about to run out.
    pub(crate) async fn bearer(&self) -> CommandResult<String> {
        let current = self.token.lock().unwrap().clone();
        let Some(t) = current else {
            return Err(CommandError::AuthFailed(
                "iniciá sesión en DBine Enterprise".into(),
            ));
        };
        if t.expires_at - Utc::now() > chrono::Duration::days(RENEW_BEFORE_DAYS) {
            return Ok(t.token);
        }
        let server = self.server().unwrap_or_default();
        let r = self
            .http()
            .post(format!("{server}/api/v1/auth/dbine/refresh"))
            .bearer_auth(&t.token)
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let fresh: Token = r
                    .json()
                    .await
                    .map_err(|e| CommandError::Internal(e.to_string()))?;
                let token = fresh.token.clone();
                self.keep_token(Some(fresh));
                Ok(token)
            }
            Ok(r) if self.refused(r.status().as_u16()).await => Err(CommandError::AuthFailed(
                purge::Why::Revoked.message().into(),
            )),
            // Unreachable for now: the old token still works a while.
            _ => Ok(t.token),
        }
    }

    /// The access ended: disconnect everything from the company and delete
    /// every local trace of it (`purge`), forget the token, and tell the UI
    /// why. Runs on a task of its own, so it finishes even when the caller is
    /// the events stream that this stops.
    pub(crate) async fn end_access(&self, why: Why) {
        let Ok(me) = get() else {
            self.end_access_now(why).await;
            return;
        };
        let _ = tauri::async_runtime::spawn(async move { me.end_access_now(why).await }).await;
    }

    async fn end_access_now(&self, why: Why) {
        if let Some(h) = self.events.lock().unwrap().take() {
            h.abort();
        }
        if let Some(h) = self.watch.lock().unwrap().take() {
            h.abort();
        }
        // The token goes first: nothing new can be asked in its name.
        self.keep_token(None);
        let state = crate::state::app_state();
        purge::purge_company_data(&self.store, state.as_ref()).await;
        {
            let mut saved = self.saved.lock().unwrap();
            // Signed out: all of it goes. Otherwise the server stays, so the
            // sign-in form still knows where to ask.
            *saved = match (why, saved.take()) {
                (Why::SignOut, _) | (_, None) => None,
                (_, Some(s)) => Some(Saved {
                    server: s.server,
                    ..Default::default()
                }),
            };
        }
        self.persist();
        self.refresh_status_fields();
        {
            let mut st = self.status.lock().unwrap();
            st.catalog = None;
            st.online = false;
            st.organization = String::new();
            st.error = why.tells_the_user().then(|| why.message().to_string());
        }
        if why.tells_the_user() {
            let _ = self.app.emit(
                "enterprise-event",
                serde_json::json!({ "kind": "session.lost", "data": { "reason": why.as_str() } }),
            );
        }
        let _ = self.app.emit(
            "enterprise-purged",
            serde_json::json!({ "reason": why.as_str(), "message": why.message() }),
        );
        self.emit_status();
    }

    /// Whether the server confirms the token (the lightest authenticated
    /// call there is today: the catalog's sync, which also refreshes it).
    /// Used to tell a revocation from a refusal about one thing, and by the
    /// periodic check.
    async fn probe(&self) -> Probe {
        let (Some(server), Some(t)) = (self.server(), self.token.lock().unwrap().clone()) else {
            return Probe::Ended;
        };
        match self
            .http()
            .get(format!("{server}/api/v1/desktop/sync"))
            .bearer_auth(&t.token)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => Probe::Valid,
            Ok(r) => match purge::refusal(r.status().as_u16()) {
                purge::Refusal::Not => Probe::Unreachable,
                _ => Probe::Ended,
            },
            Err(_) => Probe::Unreachable,
        }
    }

    /// A refusal (HTTP status) of the server or the gateway: a 401 ends the
    /// session; a 403 does only when the server, asked again, refuses the
    /// token too. Returns whether the session ended.
    pub(crate) async fn refused(&self, status: u16) -> bool {
        let ended = match purge::refusal(status) {
            purge::Refusal::Ended => true,
            purge::Refusal::Confirm => self.probe().await == Probe::Ended,
            purge::Refusal::Not => false,
        };
        if ended {
            // 401: the server refused the token. 403 that held: it refused
            // the person.
            let why = if status == 401 {
                Why::SessionLost
            } else {
                Why::Revoked
            };
            self.end_access(why).await;
        }
        ended
    }

    /// The server couldn't be reached: the company's data stays while the
    /// last successful validation is younger than `purge::OFFLINE_GRACE`.
    async fn enforce_grace(&self) {
        let last = self
            .saved
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|s| s.validated_at);
        if purge::grace_expired(last, Utc::now()) {
            self.end_access(Why::OfflineTooLong).await;
        }
    }

    /// Whether a session of a company connection is open.
    fn company_session_open() -> bool {
        crate::state::app_state().is_some_and(|s| {
            s.sessions
                .iter()
                .any(|e| e.connection_id.starts_with("ent-"))
        })
    }

    fn start_watch(self: &Arc<Self>) {
        let me = self.clone();
        let h = tauri::async_runtime::spawn(async move {
            let mut last = std::time::Instant::now();
            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;
                if me.token.lock().unwrap().is_none() {
                    return;
                }
                let every = if Self::company_session_open() {
                    purge::CHECK_WITH_SESSIONS
                } else {
                    purge::CHECK_IDLE
                };
                if last.elapsed() < every {
                    continue;
                }
                last = std::time::Instant::now();
                // A revocation purges inside `sync`; a failure that isn't one
                // is the network: keep the data, within the grace.
                if me.sync().await.is_err() && me.token.lock().unwrap().is_some() {
                    me.enforce_grace().await;
                }
            }
        });
        if let Some(old) = self.watch.lock().unwrap().replace(h) {
            old.abort();
        }
    }

    /// A call to DBine Enterprise's API for DBine, as JSON.
    pub(crate) async fn api(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> CommandResult<Value> {
        let server = self
            .server()
            .ok_or_else(|| CommandError::AuthFailed("iniciá sesión en DBine Enterprise".into()))?;
        let token = self.bearer().await?;
        let mut req = self
            .http()
            .request(method, format!("{server}/api/v1{path}"))
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let r = req
            .send()
            .await
            .map_err(|e| CommandError::Connect(format!("DBine Enterprise no responde ({e})")))?;
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if self.refused(status.as_u16()).await {
            return Err(CommandError::AuthFailed(
                purge::Why::Revoked.message().into(),
            ));
        }
        if !status.is_success() {
            let msg = v["message"]
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| format!("DBine Enterprise respondió {status}"));
            return Err(match status {
                reqwest::StatusCode::NOT_FOUND => CommandError::NotFound(msg),
                reqwest::StatusCode::FORBIDDEN => CommandError::AuthFailed(msg),
                _ => CommandError::BadRequest(msg),
            });
        }
        Ok(v)
    }

    /// Gets the catalog and makes the managed connections match it.
    pub async fn sync(&self) -> CommandResult<Status> {
        let res = self.api(reqwest::Method::GET, "/desktop/sync", None).await;
        // Signed out meanwhile: what came back belongs to nobody.
        let res = res.and_then(|v| {
            if self.token.lock().unwrap().is_none() {
                Err(CommandError::AuthFailed(Why::Revoked.message().into()))
            } else {
                Ok(v)
            }
        });
        let v = match res {
            Ok(v) => v,
            Err(e) => {
                {
                    let mut st = self.status.lock().unwrap();
                    st.online = false;
                    st.error = Some(e.to_string());
                }
                self.emit_status();
                return Err(e);
            }
        };
        let catalog: Catalog = serde_json::from_value(serde_json::json!({
            "organization": v["organization"],
            "settings": v["settings"],
            "connections": v["connections"],
            "last_event": v["last_event"],
        }))
        .map_err(|e| {
            CommandError::Internal(format!("respuesta inesperada de DBine Enterprise: {e}"))
        })?;
        // Bastion's key: pinned the first time, the same every time after.
        let url = v["bastion"]["url"].as_str().unwrap_or_default().to_string();
        let key = v["bastion"]["key"].as_str().unwrap_or_default().to_string();
        let changed = {
            let mut saved = self.saved.lock().unwrap();
            match saved.as_mut() {
                Some(s) if !s.bastion_key.is_empty() && !key.is_empty() && s.bastion_key != key => {
                    true
                }
                Some(s) => {
                    if s.bastion_key.is_empty() {
                        s.bastion_key = key;
                    }
                    s.bastion_url = url;
                    false
                }
                None => false,
            }
        };
        if changed {
            let e = CommandError::AuthFailed(
                "DBine Bastion se presentó con otra clave: si la empresa la cambió, volvé a iniciar sesión".into(),
            );
            {
                let mut st = self.status.lock().unwrap();
                st.online = false;
                st.error = Some(e.to_string());
            }
            self.emit_status();
            return Err(e);
        }
        let rows = managed_rows(&catalog);
        // What the person lost since the last sync (a connection gone, or
        // databases taken from one): its data goes now, even when the event
        // that said so was missed. Before the rows change, to know what was.
        let state = crate::state::app_state();
        let before = reach_of(&self.store.list_managed_connections().unwrap_or_default());
        let leftovers = self.store.company_connection_ids().unwrap_or_default();
        let losses = purge::losses_from_catalogs(&before, &reach_of(&rows), &leftovers);
        if !losses.is_empty() {
            let gone = purge::apply_losses(&self.store, state.as_ref(), &losses).await;
            let _ = self.app.emit("enterprise-narrowed", gone);
        }
        self.store.set_managed_connections(&rows)?;
        // Profiles no longer granted: their sessions end here too.
        if let Some(state) = crate::state::app_state() {
            let keep: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
            let gone: Vec<String> = state
                .sessions
                .iter()
                .filter(|e| e.connection_id.starts_with("ent-") && !keep.contains(&e.connection_id))
                .map(|e| e.connection_id.clone())
                .collect();
            for id in gone {
                state.close_connection_sessions(&id);
            }
        }
        if let Some(s) = self.saved.lock().unwrap().as_mut() {
            s.organization = catalog.organization.clone();
            s.email = v["user"]["email"].as_str().unwrap_or(&s.email).to_string();
            s.name = v["user"]["name"].as_str().unwrap_or(&s.name).to_string();
            s.validated_at = Some(Utc::now());
        }
        self.persist();
        self.refresh_status_fields();
        // The company requires approving the AI's changes: the saved
        // setting goes back on, so the scheduler's runs keep it too.
        if catalog.settings[crate::mcp::policy::ENTERPRISE_SETTING].as_bool() == Some(true) {
            crate::mcp::policy::keep_locked(&self.store);
        }
        {
            let mut st = self.status.lock().unwrap();
            st.online = true;
            st.error = None;
            st.catalog = Some(catalog);
        }
        self.emit_status();
        Ok(self.status())
    }

    /// Whether the company lets the AI assistant, MCP or the explorer cache
    /// use its connections (`allow_ai`, `allow_mcp`, `explorer_cache`).
    pub fn allows(&self, what: &str) -> bool {
        self.status.lock().unwrap().allows(what)
    }

    /// The driver crate a managed connection's profile goes through.
    pub(crate) fn package_of(&self, profile_id: &str) -> Option<String> {
        self.status
            .lock()
            .unwrap()
            .catalog
            .as_ref()?
            .connections
            .iter()
            .find(|c| c.profiles.iter().any(|p| p.id == profile_id))
            .map(|c| c.package.clone())
    }

    pub async fn sign_out(&self) -> CommandResult<()> {
        self.signed_out
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let token = self.token.lock().unwrap().clone();
        if let (Some(server), Some(t)) = (self.server(), token) {
            let _ = self
                .http()
                .post(format!("{server}/api/v1/auth/dbine/logout"))
                .bearer_auth(&t.token)
                .send()
                .await;
        }
        // Disconnect and delete everything of the company, as when it ends
        // the access.
        self.end_access(Why::SignOut).await;
        Ok(())
    }

    fn start_events(self: &Arc<Self>) {
        let me = self.clone();
        let h = tauri::async_runtime::spawn(async move { events::run(me).await });
        if let Some(old) = self.events.lock().unwrap().replace(h) {
            old.abort();
        }
        self.start_watch();
    }

    fn last_event(&self) -> i64 {
        self.saved
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| s.last_event)
            .unwrap_or(0)
    }

    fn set_last_event(&self, id: i64) {
        if let Some(s) = self.saved.lock().unwrap().as_mut() {
            s.last_event = id;
        }
        self.persist();
    }
}

/// What the server says about the token.
#[derive(Debug, PartialEq, Eq)]
enum Probe {
    Valid,
    /// Refused (401/403): the access ended.
    Ended,
    /// No answer, or one that isn't about the token: the network.
    Unreachable,
}

/// What each managed connection reaches (see [`purge::Reach`]).
fn reach_of(rows: &[SavedConnection]) -> purge::Reach {
    rows.iter()
        .map(|r| {
            let dbs = r
                .config
                .option(DATABASES_OPTION)
                .and_then(|v| serde_json::from_str::<Vec<String>>(v).ok());
            (r.id.clone(), dbs)
        })
        .collect()
}

/// One managed connection per profile the user may use now.
fn managed_rows(c: &Catalog) -> Vec<SavedConnection> {
    let mut out = Vec::new();
    for conn in &c.connections {
        let granted: Vec<&CatalogProfile> = conn
            .profiles
            .iter()
            .filter(|p| p.access.is_some())
            .collect();
        for p in &granted {
            let name = if granted.len() > 1 {
                format!("{} · {}", conn.name, p.name)
            } else {
                conn.name.clone()
            };
            let mut config = ConnectionConfig {
                driver: conn.driver.clone(),
                read_only: p.read_only,
                options: [
                    (PROFILE_OPTION.to_string(), p.id.clone()),
                    (CONNECTION_OPTION.to_string(), conn.id.clone()),
                    (PROFILE_NAME_OPTION.to_string(), p.name.clone()),
                ]
                .into(),
                ..Default::default()
            };
            if let Some(dbs) = p
                .access
                .as_ref()
                .and_then(|a| a["databases"].as_array())
                .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            {
                config.options.insert(
                    DATABASES_OPTION.to_string(),
                    serde_json::to_string(&dbs).unwrap_or_default(),
                );
            }
            out.push(SavedConnection {
                id: connection_id(&p.id),
                name,
                color: None,
                config,
                save_password: false,
                folder_id: None,
                tags: if p.production {
                    vec![dbine_core::production::PROD_TAG.to_string()]
                } else {
                    Vec::new()
                },
                mcp_level: Some("disabled".into()),
                updated_at: String::new(),
            });
        }
    }
    out
}

// ---- commands ----

#[derive(Deserialize)]
pub struct StatusArgs {
    /// The window forgot the pending loss with this id.
    pub ack_loss: String,
}

#[derive(Serialize)]
pub struct StatusOut {
    #[serde(flatten)]
    pub status: Status,
    /// What the window still has to forget (see [`purge::PendingLoss`]).
    pub pending_loss: Option<purge::PendingLoss>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn enterprise_status(args: Option<StatusArgs>) -> CommandResult<StatusOut> {
    let e = get()?;
    if let Some(a) = args {
        purge::ack_loss(&e.store, &a.ack_loss);
    }
    Ok(StatusOut {
        status: e.status(),
        pending_loss: purge::pending_loss(&e.store),
    })
}

#[derive(Deserialize)]
pub struct SignInArgs {
    pub server: String,
    /// The page the browser shows once signed in, in the UI's language.
    pub done_page: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn enterprise_sign_in(args: SignInArgs) -> CommandResult<Status> {
    let e = get()?;
    let server = normalize_server(&args.server)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    if let Some(old) = e.cancel_sign_in.lock().unwrap().replace(tx) {
        let _ = old.send(());
    }
    let (_, device_public) = device_key()?;
    let name = device_name();
    let fresh = e.signed_out.load(std::sync::atomic::Ordering::Relaxed);
    let signed = tokio::select! {
        r = signin::run(&e.app, e.http(), &server, &args.done_page, &device_public, &name, fresh) => r?,
        _ = rx => return Err(CommandError::Cancelled),
    };
    e.signed_out
        .store(false, std::sync::atomic::Ordering::Relaxed);
    // Another account's managed connections go first.
    if e.saved
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|s| s.server != server || s.email != signed.email)
    {
        e.end_access(Why::OtherAccount).await;
    }
    *e.saved.lock().unwrap() = Some(Saved {
        server,
        email: signed.email,
        name: signed.name,
        organization: String::new(),
        last_event: 0,
        bastion_url: String::new(),
        bastion_key: String::new(),
        validated_at: Some(Utc::now()),
    });
    e.keep_token(Some(Token {
        token: signed.token,
        expires_at: signed.expires_at,
    }));
    e.persist();
    let status = e.sync().await?;
    let last = status.catalog.as_ref().map(|c| c.last_event).unwrap_or(0);
    e.set_last_event(last);
    e.start_events();
    Ok(status)
}

#[tauri::command]
pub async fn enterprise_cancel_sign_in() -> CommandResult<()> {
    if let Some(tx) = get()?.cancel_sign_in.lock().unwrap().take() {
        let _ = tx.send(());
    }
    Ok(())
}

#[tauri::command]
pub async fn enterprise_sign_out() -> CommandResult<()> {
    get()?.sign_out().await
}

#[tauri::command]
pub async fn enterprise_sync() -> CommandResult<Status> {
    get()?.sync().await
}

#[derive(Deserialize)]
pub struct RequestArgs {
    pub profile_id: String,
    pub databases: Option<Vec<String>>,
    pub hours: Option<u32>,
    pub until: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub outside_hours: bool,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn enterprise_request(args: RequestArgs) -> CommandResult<String> {
    let e = get()?;
    let v = e
        .api(
            reqwest::Method::POST,
            "/desktop/requests",
            Some(&serde_json::json!({
                "profile_id": args.profile_id, "databases": args.databases,
                "hours": args.hours, "until": args.until, "reason": args.reason,
                "outside_hours": args.outside_hours,
            })),
        )
        .await?;
    let _ = e.sync().await;
    Ok(v["id"].as_str().unwrap_or_default().to_string())
}

#[derive(Deserialize)]
pub struct RunningArg {
    pub statement: String,
    pub seconds: u64,
}

#[derive(Deserialize)]
pub struct ExtendArgs {
    pub profile_id: String,
    pub hours: Option<u32>,
    pub until: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub running: Vec<RunningArg>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn enterprise_extend(args: ExtendArgs) -> CommandResult<String> {
    let e = get()?;
    let running: Vec<Value> = args
        .running
        .iter()
        .map(|r| {
            // Long scripts are cut: the approver needs to recognize it.
            let statement: String = r.statement.chars().take(4000).collect();
            serde_json::json!({ "statement": statement, "seconds": r.seconds })
        })
        .collect();
    let v = e
        .api(
            reqwest::Method::POST,
            "/desktop/extensions",
            Some(&serde_json::json!({
                "profile_id": args.profile_id, "hours": args.hours, "until": args.until,
                "reason": args.reason, "running": running,
            })),
        )
        .await?;
    let _ = e.sync().await;
    Ok(v["id"].as_str().unwrap_or_default().to_string())
}

#[derive(Deserialize)]
pub struct CancelArgs {
    pub request_id: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn enterprise_cancel_request(args: CancelArgs) -> CommandResult<()> {
    let e = get()?;
    let path = format!("/desktop/requests/{}/cancel", urlencoding(&args.request_id));
    e.api(reqwest::Method::POST, &path, None).await?;
    let _ = e.sync().await;
    Ok(())
}

#[tauri::command]
pub async fn enterprise_requests() -> CommandResult<Value> {
    get()?
        .api(reqwest::Method::GET, "/desktop/requests", None)
        .await
}

#[derive(Deserialize)]
pub struct NotifyArgs {
    pub title: String,
    pub body: String,
}

/// A system notification, worded by the UI in the user's language: shown
/// when DBine isn't the window in front.
#[tauri::command(rename_all = "camelCase")]
pub async fn enterprise_notify(app: AppHandle, args: NotifyArgs) -> CommandResult<()> {
    use tauri_plugin_notification::NotificationExt;
    app.notification()
        .builder()
        .title(args.title)
        .body(args.body)
        .show()
        .map_err(|e| CommandError::Internal(e.to_string()))
}

fn urlencoding(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_production_profile_is_tagged_prod_and_an_older_console_sends_none() {
        let cat: Catalog = serde_json::from_value(serde_json::json!({
            "organization": "ACME", "settings": {}, "last_event": 1,
            "connections": [{"id": "c1", "name": "Ventas", "driver": "postgres", "package": "postgres", "profiles": [
                {"id": "p1", "name": "DBA", "production": true, "access": {"databases": null, "until": null}, "pending_request": null},
                {"id": "p2", "name": "Lectura", "access": {"databases": null, "until": null}, "pending_request": null}
            ]}]
        }))
        .unwrap();
        let rows = managed_rows(&cat);
        assert_eq!(rows[0].tags, vec!["prod".to_string()]);
        assert!(rows[1].tags.is_empty());
    }

    /// The AI's view of the session reads the status under one lock: with
    /// two (the old `(lock().signed_in, allows(..))`) the thread waited for
    /// itself and the assistant never answered.
    #[test]
    fn the_ai_session_view_does_not_deadlock_on_the_status() {
        let status = Mutex::new(Status::default());
        assert_eq!(ai_view(&status), (false, false));
        {
            let mut st = status.lock().unwrap();
            st.signed_in = true;
            st.catalog = Some(
                serde_json::from_value(serde_json::json!({
                    "organization": "ACME", "settings": {"allow_ai": true},
                    "last_event": 1, "connections": []
                }))
                .unwrap(),
            );
        }
        let status = std::sync::Arc::new(status);
        let (tx, rx) = std::sync::mpsc::channel();
        let s = status.clone();
        std::thread::spawn(move || {
            let _ = tx.send(ai_view(&s));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("ai_view hung on the status lock");
        assert_eq!(got, (true, true));
    }

    #[test]
    fn servers_are_https_except_this_machine() {
        assert_eq!(
            normalize_server("dbine.acme.com/").unwrap(),
            "https://dbine.acme.com"
        );
        assert_eq!(
            normalize_server(" https://dbine.acme.com:8443 ").unwrap(),
            "https://dbine.acme.com:8443"
        );
        assert_eq!(
            normalize_server("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert!(normalize_server("http://dbine.acme.com").is_err());
        assert!(normalize_server("ftp://x").is_err());
        assert!(normalize_server("").is_err());
    }

    #[test]
    fn one_managed_connection_per_granted_profile() {
        let cat: Catalog = serde_json::from_value(serde_json::json!({
            "organization": "ACME", "settings": {}, "last_event": 3,
            "connections": [
                {"id": "c1", "name": "Ventas", "driver": "postgres", "package": "postgres", "profiles": [
                    {"id": "p1", "name": "Reportes", "read_only": true, "access": {"databases": null, "until": null}, "pending_request": null},
                    {"id": "p2", "name": "Desarrollo", "access": {"databases": null, "until": null}, "pending_request": null},
                    {"id": "p3", "name": "DBA", "access": null, "pending_request": null}
                ]},
                {"id": "c2", "name": "ERP", "driver": "sqlserver", "package": "sqlserver", "profiles": [
                    {"id": "p4", "name": "Lectura", "access": {"databases": ["ERP"], "until": "2026-11-05T10:00:00Z"}, "pending_request": null}
                ]},
                {"id": "c3", "name": "HR", "driver": "mysql", "package": "mysql", "profiles": [
                    {"id": "p5", "name": "Lectura", "access": null, "pending_request": {"id": "r1"}}
                ]}
            ]
        }))
        .unwrap();
        let rows = managed_rows(&cat);
        let names: Vec<_> = rows
            .iter()
            .map(|r| (r.id.as_str(), r.name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("ent-p1", "Ventas · Reportes"),
                ("ent-p2", "Ventas · Desarrollo"),
                ("ent-p4", "ERP")
            ]
        );
        let r = &rows[0];
        assert!(is_managed(&r.config));
        assert_eq!(r.config.option(PROFILE_OPTION), Some("p1"));
        assert_eq!(r.config.driver, "postgres");
        assert!(r.config.read_only);
        // Nothing about the server.
        assert!(
            r.config.host.is_empty() && r.config.username.is_none() && r.config.password.is_none()
        );
        assert_eq!(r.mcp_level.as_deref(), Some("disabled"));
    }

    #[test]
    fn the_databases_a_person_may_use_are_kept_in_the_row_and_read_back() {
        let cat: Catalog = serde_json::from_value(serde_json::json!({
            "organization": "ACME", "settings": {}, "last_event": 3,
            "connections": [
                {"id": "c2", "name": "ERP", "driver": "sqlserver", "package": "sqlserver", "profiles": [
                    {"id": "p4", "name": "Lectura", "access": {"databases": ["ERP", "HR"], "until": null}, "pending_request": null},
                    {"id": "p5", "name": "Todo", "access": {"databases": null, "until": null}, "pending_request": null}
                ]}
            ]
        }))
        .unwrap();
        let rows = managed_rows(&cat);
        let reach = reach_of(&rows);
        assert_eq!(
            reach["ent-p4"],
            Some(vec!["ERP".to_string(), "HR".to_string()])
        );
        assert_eq!(reach["ent-p5"], None, "every database");
        // The sync then sees what a smaller catalog took away.
        let mut smaller = reach.clone();
        smaller.insert("ent-p4".into(), Some(vec!["HR".to_string()]));
        smaller.remove("ent-p5");
        let losses = purge::losses_from_catalogs(&reach, &smaller, &[]);
        assert_eq!(
            losses,
            vec![
                purge::Loss::Databases {
                    connection_id: "ent-p4".into(),
                    named: vec!["ERP".to_string()],
                    keep: Some(vec!["HR".to_string()])
                },
                purge::Loss::Whole("ent-p5".into()),
            ]
        );
    }
}
