//! "On connect": statements a connection runs in every new session, before
//! anything else (docs/connections.md#on-connect). Each tab, the explorer,
//! MCP and the assistant open sessions of their own, and each one runs the
//! setup when it opens.
//!
//! - The text and how each `${NAME}` gets its value are connection options
//!   ([`TEXT`], [`VARS`]): they travel with the connection (cloud backup,
//!   export). Values never do: a value typed in the form is kept in the
//!   keychain under [`keychain_id`] (apart from the connection's own
//!   secrets, which the cloud backup carries), one asked when connecting
//!   stays in memory for the run, and the others come from an environment
//!   variable or a secret source (the connection's `secret_sources`, under
//!   `on_connect.NAME`) when the session opens.
//! - Values are written into the statements as literals of the engine's
//!   language ([`text`]), and only there: the driver gets them in the
//!   statement it runs, nothing else does. History, logs, errors, MCP and
//!   the assistant see the text with `${NAME}`.
//! - A text that came from outside this computer (sync, import) runs only
//!   after the user confirms it here, bound to the exact text and how its
//!   variables are read ([`digest`]): a changed text asks again.
//! - On a read-only connection only session statements run
//!   ([`text::read_only_refusal`]).
//! - A statement that fails leaves no session: the error names it, as
//!   written.

pub mod commands;
pub mod templates;
pub mod text;

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::secret_sources::{self as defs, SecretSources};
use dbine_core::secrets::{self, Secrets};
use dbine_driver::read_only::ReadOnlySession;
use dbine_driver::{ConnectionConfig, Driver, Language, QueryOutcome, Session};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};

/// The connection option with the setup's text.
pub const TEXT: &str = "on_connect";
/// The connection option with how each variable gets its value (JSON).
pub const VARS: &str = "on_connect_vars";
/// A variable's field key: its secret source in `secret_sources`, and the
/// form's option for a value typed there (moved to the keychain on save).
pub const FIELD_PREFIX: &str = "on_connect.";

/// The keychain entry of a connection's typed values, apart from its
/// secrets (the cloud backup carries those; these never travel).
pub fn keychain_id(connection_id: &str) -> String {
    format!("on_connect:{connection_id}")
}

/// The variable a field key stands for (`on_connect.TOKEN` → `TOKEN`).
pub fn variable_of(field: &str) -> Option<&str> {
    field.strip_prefix(FIELD_PREFIX)
}

pub fn field_of(name: &str) -> String {
    format!("{FIELD_PREFIX}{name}")
}

/// Where a variable's value comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum VarSource {
    /// Typed in the form, kept in the keychain.
    Keychain,
    /// Asked when connecting, kept in memory for the run.
    Ask,
    /// An environment variable of DBine's process.
    Env { name: String },
    /// A secret source (command, 1Password, Vault…): the definition is the
    /// connection's `secret_sources` entry for `on_connect.NAME`.
    Source,
}

pub type VarDefs = BTreeMap<String, VarSource>;

/// A connection's setup, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Definition {
    pub text: String,
    #[serde(default)]
    pub vars: VarDefs,
}

/// The setup's options taken out of `cfg` (the driver never sees them).
/// `None` when it has none; `Some(Err)` when the variables don't read.
pub fn take(cfg: &mut ConnectionConfig) -> Option<Result<Definition, String>> {
    let text = cfg.options.remove(TEXT);
    let vars = cfg.options.remove(VARS);
    let text = text.filter(|t| !t.trim().is_empty())?;
    Some(read_vars(vars.as_deref()).map(|vars| Definition { text, vars }))
}

/// The setup a config has (left in it).
pub fn read(cfg: &ConnectionConfig) -> Option<Result<Definition, String>> {
    take(&mut cfg.clone())
}

fn read_vars(json: Option<&str>) -> Result<VarDefs, String> {
    match json.map(str::trim).filter(|j| !j.is_empty()) {
        None => Ok(VarDefs::new()),
        Some(j) => serde_json::from_str(j).map_err(|e| {
            format!("las variables de la configuración al conectar no se pudieron leer: {e}")
        }),
    }
}

/// Store `def` in `cfg`'s options (removed when there's no text).
pub fn write(cfg: &mut ConnectionConfig, def: &Definition) {
    if def.text.trim().is_empty() {
        cfg.options.remove(TEXT);
        cfg.options.remove(VARS);
        return;
    }
    cfg.options.insert(TEXT.into(), def.text.clone());
    if def.vars.is_empty() {
        cfg.options.remove(VARS);
    } else if let Ok(j) = serde_json::to_string(&def.vars) {
        cfg.options.insert(VARS.into(), j);
    }
}

/// What a confirmation is bound to: the connection, the exact text and how
/// each variable is read (an environment variable's name matters as much
/// as the text). Hex SHA-256.
pub fn digest(connection_id: &str, def: &Definition) -> String {
    let vars = serde_json::to_string(&def.vars).unwrap_or_default();
    defs::command_digest(
        "on-connect",
        &format!("{connection_id}\u{0}{}\u{0}{vars}", def.text),
    )
}

pub fn is_confirmed(connection_id: &str, def: &Definition) -> bool {
    defs::is_approved(&digest(connection_id, def))
}

/// Whether the form's setup needs the user's confirmation before it runs or
/// is saved as confirmed (as `dbine_core::secret_sources::needs_confirmation`
/// for a field's source): while the connection being edited, or the one the
/// form is a copy of, has an unconfirmed or unreadable setup, whatever the
/// form sends does (the form rewrites what it loads). Otherwise, a setup
/// that some saved connection has, exactly, unconfirmed, came from outside.
pub fn needs_confirmation(
    saved: &[dbine_core::SavedConnection],
    editing: Option<&str>,
    duplicate_of: Option<&str>,
    def: &Definition,
) -> bool {
    let loaded_from = [editing, duplicate_of]
        .into_iter()
        .flatten()
        .filter(|i| !i.is_empty());
    for c in loaded_from.filter_map(|id| saved.iter().find(|c| c.id == id)) {
        match read(&c.config) {
            None => {}
            Some(Err(_)) => return true,
            Some(Ok(d)) if !is_confirmed(&c.id, &d) => return true,
            Some(Ok(_)) => {}
        }
    }
    saved
        .iter()
        .any(|c| matches!(read(&c.config), Some(Ok(d)) if d == *def && !is_confirmed(&c.id, &d)))
}

/// The values typed in the form for its variables (options
/// `on_connect.NAME`), taken out of `cfg`: they never stay in a config.
pub fn take_typed(cfg: &mut ConnectionConfig) -> BTreeMap<String, String> {
    let keys: Vec<String> = cfg
        .options
        .keys()
        .filter(|k| variable_of(k).is_some())
        .cloned()
        .collect();
    keys.into_iter()
        .filter_map(|k| {
            let v = cfg.options.remove(&k)?;
            Some((variable_of(&k)?.to_string(), v))
        })
        .collect()
}

/// The connection option that tells a driver its session runs a setup:
/// no reconnecting by itself, since a new connection wouldn't have it.
pub const SESSION_SETUP: &str = "session_setup";

/// Whether the engine keeps a session between statements, so a setup has
/// something to set. The others (each request on its own, or no session
/// statements at all) are listed with their reason in
/// docs/engine-support.md#on-connect.
pub fn supported(driver_id: &str) -> bool {
    !matches!(
        driver_id,
        // HTTP APIs without a session: each request stands alone.
        "athena"
            | "chroma"
            | "cosmosdb"
            | "couchbase"
            | "couchdb"
            | "dremio"
            | "dynamodb"
            | "elasticsearch"
            | "opendistro"
            | "opensearch"
            | "helixdb"
            | "influxdb"
            | "influxdb1"
            | "influxdb3"
            | "iotdb"
            | "timechodb"
            | "milvus"
            | "orientdb"
            | "pinecone"
            | "powerbi"
            | "qdrant"
            | "solr"
            | "tdengine"
            | "weaviate"
            // No session statements in the language.
            | "ahnlich"
            | "ahnlich-ai"
            | "etcd"
            | "faiss"
            | "lancedb"
            | "spanner"
            | "flightsql"
            // q's state is the server process's, shared by every client.
            | "kdb"
    )
}

/// The setup ready to run: its text and the values of the variables it
/// uses (wiped when dropped).
pub struct Setup {
    pub connection_id: String,
    pub text: String,
    values: Values,
}

impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("on_connect::Setup")
            .field("connection_id", &self.connection_id)
            .field("text", &self.text)
            .field("values", &self.values.0.len())
            .finish()
    }
}

/// Variable values; wiped when dropped, never printed.
#[derive(Default)]
pub struct Values(BTreeMap<String, String>);

impl Values {
    pub fn insert(&mut self, name: String, value: String) {
        if let Some(mut old) = self.0.insert(name, value) {
            defs::wipe(&mut old);
        }
    }
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }
    fn pairs(&self) -> Vec<(&str, &str)> {
        self.0
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }
}

impl Drop for Values {
    fn drop(&mut self) {
        for v in self.0.values_mut() {
            defs::wipe(v);
        }
    }
}

impl Setup {
    /// A setup with its values given (tests).
    #[cfg(test)]
    pub fn new(connection_id: &str, text: &str, values: Values) -> Self {
        Setup {
            connection_id: connection_id.to_string(),
            text: text.to_string(),
            values,
        }
    }
}

/// Values asked when connecting, per connection, for the run.
static ASKED: LazyLock<Mutex<HashMap<String, Values>>> = LazyLock::new(Mutex::default);
/// Where the setup left a connection's sessions opened without a database
/// (its `USE`): the explorer expands it first.
static LANDED: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Mutex::default);

/// Keep values the user typed for "ask" variables, for this run.
pub fn remember_asked(connection_id: &str, typed: BTreeMap<String, String>) {
    let mut all = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    let entry = all.entry(connection_id.to_string()).or_default();
    for (k, v) in typed {
        entry.insert(k, v);
    }
}

/// Forget what this run knows of a connection's setup (disconnect, edit,
/// delete, a failed setup): asked values and where it landed.
pub fn forget_run(connection_id: &str) {
    ASKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(connection_id);
    LANDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(connection_id);
}

/// The database the setup's `USE` left the connection's sessions in.
pub fn landed(connection_id: &str) -> Option<String> {
    LANDED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(connection_id)
        .cloned()
}

/// What the UI shows to confirm a setup that came from outside: the
/// connection and the exact text, with how each variable is read.
#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub connection_id: Option<String>,
    pub connection_name: String,
    pub text: String,
    pub vars: VarDefs,
}

/// Variables asked when connecting that have no value yet this run.
#[derive(Debug, Clone, Serialize)]
pub struct Ask {
    pub connection_id: String,
    pub connection_name: String,
    pub names: Vec<String>,
}

/// The driver of an engine id.
fn driver_of(id: &str) -> CommandResult<&'static std::sync::Arc<dyn Driver>> {
    dbine_drivers::find(id).ok_or_else(|| CommandError::BadRequest(format!("no hay driver '{id}'")))
}

/// The setup of a saved connection, ready to run: confirmed here, with the
/// values of the variables it uses. `def` was taken from its config
/// ([`take`]); `sources` and `tokens` are the connection's.
pub async fn prepare(
    state: &AppState,
    connection_id: &str,
    connection_name: &str,
    cfg: &ConnectionConfig,
    def: Result<Definition, String>,
    sources: &SecretSources,
    tokens: &Secrets,
) -> CommandResult<Option<Setup>> {
    // The company's connections are set up by DBine Enterprise.
    if crate::enterprise::is_managed(cfg) || !supported(&cfg.driver) {
        return Ok(None);
    }
    let def = def.map_err(CommandError::BadRequest)?;
    if !is_confirmed(connection_id, &def) {
        return Err(CommandError::OnConnectApproval(Box::new(Approval {
            connection_id: Some(connection_id.to_string()),
            connection_name: connection_name.to_string(),
            text: def.text.clone(),
            vars: def.vars.clone(),
        })));
    }
    let driver = driver_of(&cfg.driver)?;
    let origin = crate::secret_sources::Origin::Saved {
        id: connection_id,
        name: connection_name,
    };
    let keychain = || -> CommandResult<Secrets> {
        let id = keychain_id(connection_id);
        if let Some(s) = state.keychain_cache.get(&id) {
            return Ok(s.clone());
        }
        let s = secrets::get(&id)?;
        state.keychain_cache.insert(id, s.clone());
        Ok(s)
    };
    let asked = |name: &str| {
        ASKED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(connection_id)
            .and_then(|v| v.get(name).map(str::to_string))
    };
    let values = resolve(
        &state.store,
        driver.as_ref(),
        &def,
        origin,
        sources,
        tokens,
        keychain,
        asked,
    )
    .await
    .map_err(|e| match e {
        Resolve::Ask(names) => CommandError::OnConnectValues(Box::new(Ask {
            connection_id: connection_id.to_string(),
            connection_name: connection_name.to_string(),
            names,
        })),
        Resolve::Failed(e) => e,
    })?;
    Ok(Some(Setup {
        connection_id: connection_id.to_string(),
        text: def.text,
        values,
    }))
}

/// The form's setup ("Probar"), ready to run: its options and typed values
/// taken out of `cfg`. Typed in the form counts as confirmed; a setup that
/// came from outside asks first ([`needs_confirmation`]). A variable kept
/// in the keychain and left empty takes the edited connection's value.
#[allow(clippy::too_many_arguments)]
pub async fn prepare_form(
    state: &AppState,
    cfg: &mut ConnectionConfig,
    editing: Option<&str>,
    duplicate_of: Option<&str>,
    connection_name: &str,
    sources: &SecretSources,
    tokens: &Secrets,
) -> CommandResult<Option<Setup>> {
    let mut typed = take_typed(cfg);
    let Some(def) = take(cfg) else {
        return Ok(None);
    };
    if crate::enterprise::is_managed(cfg) || !supported(&cfg.driver) {
        return Ok(None);
    }
    let def = def.map_err(CommandError::BadRequest)?;
    let driver = driver_of(&cfg.driver)?;
    commands::validate(driver.as_ref(), &def.text).map_err(CommandError::BadRequest)?;
    if !is_confirmed(editing.unwrap_or(""), &def)
        && needs_confirmation(
            &state.store.list_connections()?,
            editing,
            duplicate_of,
            &def,
        )
    {
        return Err(CommandError::OnConnectApproval(Box::new(Approval {
            connection_id: editing.map(str::to_string),
            connection_name: connection_name.to_string(),
            text: def.text.clone(),
            vars: def.vars.clone(),
        })));
    }
    let origin = crate::secret_sources::Origin::Form {
        id: editing,
        duplicate_of,
        name: connection_name,
    };
    let keychain = || -> CommandResult<Secrets> {
        let mut s = match editing {
            Some(id) => secrets::get(&keychain_id(id))?,
            None => Secrets::new(),
        };
        for (k, v) in typed.iter_mut() {
            if !v.is_empty() {
                s.insert(k.clone(), std::mem::take(v));
            }
        }
        Ok(s)
    };
    let asked = |name: &str| {
        let all = ASKED.lock().unwrap_or_else(|e| e.into_inner());
        [editing.unwrap_or(""), ""]
            .iter()
            .find_map(|id| all.get(*id).and_then(|v| v.get(name)).map(str::to_string))
    };
    let values = resolve(
        &state.store,
        driver.as_ref(),
        &def,
        origin,
        sources,
        tokens,
        keychain,
        asked,
    )
    .await
    .map_err(|e| match e {
        Resolve::Ask(names) => CommandError::OnConnectValues(Box::new(Ask {
            connection_id: String::new(),
            connection_name: connection_name.to_string(),
            names,
        })),
        Resolve::Failed(e) => e,
    });
    for v in typed.values_mut() {
        defs::wipe(v);
    }
    Ok(Some(Setup {
        connection_id: String::new(),
        text: def.text,
        values: values?,
    }))
}

pub enum Resolve {
    /// These "ask" variables have no value yet.
    Ask(Vec<String>),
    Failed(CommandError),
}

impl From<CommandError> for Resolve {
    fn from(e: CommandError) -> Self {
        Resolve::Failed(e)
    }
}

/// The values of the variables `def`'s text uses.
#[allow(clippy::too_many_arguments)]
pub async fn resolve(
    store: &dbine_core::StateStore,
    driver: &dyn Driver,
    def: &Definition,
    origin: crate::secret_sources::Origin<'_>,
    sources: &SecretSources,
    tokens: &Secrets,
    keychain: impl FnOnce() -> CommandResult<Secrets>,
    asked: impl Fn(&str) -> Option<String>,
) -> Result<Values, Resolve> {
    let used =
        text::used_names(&def.text, &text::dialect(driver)).map_err(CommandError::BadRequest)?;
    let mut values = Values::default();
    let mut missing = Vec::new();
    let mut keychain = Some(keychain);
    let mut kept: Option<Secrets> = None;
    for name in used {
        let bad = |m: String| Resolve::Failed(CommandError::SecretSource(m));
        match def.vars.get(&name).unwrap_or(&VarSource::Keychain) {
            VarSource::Keychain => {
                if kept.is_none() {
                    let read = keychain.take().map(|k| k()).transpose()?;
                    kept = Some(read.unwrap_or_default());
                }
                match kept.as_ref().and_then(|k| k.get(&name)) {
                    Some(v) if !v.is_empty() => values.insert(name, v.clone()),
                    _ => {
                        return Err(bad(format!(
                            "la variable ${{{name}}} no tiene un valor guardado: escribilo en «Al conectar» de la conexión"
                        )))
                    }
                }
            }
            VarSource::Ask => match asked(&name) {
                Some(v) => values.insert(name, v),
                None => missing.push(name),
            },
            VarSource::Env { name: env } => match std::env::var(env) {
                Ok(v) if !v.is_empty() => values.insert(name, v),
                _ => {
                    return Err(bad(format!(
                        "la variable ${{{name}}} toma su valor de la variable de entorno {env}, que no está definida"
                    )))
                }
            },
            VarSource::Source => {
                let field = field_of(&name);
                let Some(src) = sources.get(&field) else {
                    return Err(bad(format!(
                        "la variable ${{{name}}} no tiene definido de dónde sale su valor"
                    )));
                };
                let info = Some(driver.info());
                let r = crate::secret_sources::resolve_field(store, origin, info, &field, src, tokens)
                    .await?;
                values.insert(name, r.value.clone());
            }
        }
    }
    if let Some(mut k) = kept {
        for v in k.values_mut() {
            defs::wipe(v);
        }
    }
    if !missing.is_empty() {
        return Err(Resolve::Ask(missing));
    }
    Ok(values)
}

/// Open a session on `cfg`'s driver and run the setup in it (`setup`
/// `None`: just the session, as `dbine_drivers::open_session`). SQL
/// sessions of read-only connections are wrapped by the read-only guard
/// after the setup, which went through [`text::read_only_refusal`].
pub async fn open(
    cfg: &ConnectionConfig,
    database: Option<&str>,
    setup: Option<&Setup>,
) -> CommandResult<Box<dyn Session>> {
    let Some(setup) = setup else {
        return Ok(dbine_drivers::open_session(cfg, database).await?);
    };
    let driver = driver_of(&cfg.driver)?;
    let database = database.filter(|d| !d.is_empty());
    // A driver that would replace a broken connection by itself (SQL
    // Server, MySQL, Oracle, Memgraph) fails the session instead: the app
    // opens the next one through here, with the setup.
    let mut with_setup = cfg.clone();
    with_setup
        .options
        .insert(SESSION_SETUP.into(), "true".into());
    let cfg = &with_setup;
    let session = match driver.connect(cfg, database).await {
        Ok(mut s) => {
            let at = run(
                s.as_mut(),
                driver.as_ref(),
                setup,
                database.is_some(),
                cfg.read_only,
            )
            .await?;
            // A form's test (no id) doesn't say where the saved one lands.
            if database.is_none() && !setup.connection_id.is_empty() {
                let mut l = LANDED.lock().unwrap_or_else(|e| e.into_inner());
                match at {
                    Some(db) => l.insert(setup.connection_id.clone(), db),
                    None => l.remove(&setup.connection_id),
                };
            }
            s
        }
        // The database may be one the setup itself attaches (DuckDB's
        // ATTACH … AS remote; USE remote) in a new instance: open without
        // one, run the whole setup, and keep the session if it landed there.
        Err(e) if database.is_some() && has_landing(driver.as_ref(), &setup.text) => {
            let Ok(mut s) = driver.connect(cfg, None).await else {
                return Err(e.into());
            };
            match run(s.as_mut(), driver.as_ref(), setup, false, cfg.read_only).await {
                Ok(at) if at.as_deref() == database => s,
                _ => return Err(e.into()),
            }
        }
        Err(e) => return Err(e.into()),
    };
    Ok(
        if cfg.read_only && driver.info().language == Language::Sql {
            Box::new(ReadOnlySession::with_dialect(
                session,
                driver.script_dialect(),
            ))
        } else {
            session
        },
    )
}

fn has_landing(driver: &dyn Driver, text: &str) -> bool {
    text::units(driver, text)
        .map(|u| u.iter().any(|u| text::is_landing(driver, &u.text)))
        .unwrap_or(false)
}

/// Run the setup's statements on `session`, in order. `in_database`: the
/// session was opened for one database, so the statements that choose
/// where it lands are left out. Returns the database the statements moved
/// it to, if any. A failed statement is the error, naming it as written;
/// the caller drops the session.
pub async fn run(
    session: &mut dyn Session,
    driver: &dyn Driver,
    setup: &Setup,
    in_database: bool,
    read_only: bool,
) -> CommandResult<Option<String>> {
    let fail = |m: String| {
        forget_asked(&setup.connection_id);
        CommandError::Connect(m)
    };
    let units = text::units(driver, &setup.text)
        .map_err(|e| fail(format!("la configuración al conectar no se pudo leer: {e}")))?;
    let d = text::dialect(driver);
    let all = text::placeholders(&setup.text, &d)
        .map_err(|e| fail(format!("la configuración al conectar no se pudo leer: {e}")))?;
    let sql = driver.info().language == Language::Sql;
    let mut landed = None;
    for u in &units {
        if in_database && text::is_landing(driver, &u.text) {
            continue;
        }
        let shown = text::shown(&u.text);
        let mut stmt = text::expand(driver, u, &all, |n| setup.values.get(n)).map_err(|e| {
            fail(format!(
                "la configuración al conectar falló en la sentencia {} («{shown}»): {e}",
                u.number
            ))
        })?;
        // Checked as written and as it runs (a raw value is part of the
        // statement); the message shows it as written.
        if read_only
            && sql
            && (text::read_only_refusal(driver, &u.text).is_some()
                || text::read_only_refusal(driver, &stmt).is_some())
        {
            defs::wipe(&mut stmt);
            return Err(fail(format!(
                "conexión de solo lectura: la configuración al conectar solo puede tener sentencias de sesión (SET, USE, ALTER SESSION, ATTACH … READ_ONLY…); se bloqueó la sentencia {} («{shown}»)",
                u.number
            )));
        }
        let mut out = QueryOutcome::default();
        let r = session.execute(&stmt, 10, &mut out).await;
        let err = match r {
            Err(e) => Some(e.to_string()),
            Ok(()) => out
                .error
                .clone()
                .or_else(|| out.errors.first().map(|e| e.message.clone())),
        };
        defs::wipe(&mut stmt);
        if let Some(e) = err {
            let e = text::redact(driver, &e, &setup.values.pairs());
            tracing::info!(
                "on connect: statement {} of {} failed",
                u.number,
                setup.connection_id
            );
            return Err(fail(format!(
                "la configuración al conectar falló en la sentencia {} («{shown}»): {e}",
                u.number
            )));
        }
        if let Some(db) = out.database.filter(|d| !d.is_empty()) {
            landed = Some(db);
        }
    }
    Ok(landed)
}

fn forget_asked(connection_id: &str) {
    ASKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(connection_id);
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
