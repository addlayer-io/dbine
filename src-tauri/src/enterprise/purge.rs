//! When the company's access ends, nothing of it stays on this machine.
//!
//! DBine Enterprise's connections (ids `ent-…`, managed rows) and everything
//! DBine learned through them are the company's: if the person is fired, the
//! company revokes their access and this client must disconnect from it and
//! delete the local data tied to it. [`purge_company_data`] does all of it,
//! idempotently and best effort (a store that is missing or fails never
//! stops the rest); [`Why`] says what ended the access.
//!
//! Where the data lives, and what this clears:
//!
//! | what | where | cleared by |
//! |---|---|---|
//! | the managed connection rows (`temporary = 2`), their saved queries, migrations, contexts, history, backup rows, lineage links, scheduled tasks | `state.db` | `StateStore::purge_company_data` |
//! | the explorer cache, every kind (`databases`, `objects`, `columns`, `lineage`…) | `cache.db` | `ExplorerCache::forget_prefix` |
//! | query results (rows) | the results store | `results_store::purge_company` (they are never stored: this is the second lock) |
//! | live sessions, tunnels, function catalogs, kept object lists, typed and keychain-read secrets | memory | `AppState::forget_company_memory` |
//! | the cross-lineage index and what it resolved to company connections | memory | `cross::forget_company` |
//! | the gateway's drivers and their streams | memory | `gateway::forget_drivers` |
//! | the token and the sign-in | keychain, `local.enterprise` | `Enterprise::end_access` |
//! | the UI's open tabs, drafts and AI chats about company connections | the window | the `enterprise-purged` event, and [`PendingLoss`] until the window acknowledges it |
//!
//! When the person loses only part of the access (one connection, or some
//! databases of one: the server's `access.narrowed` event, or the catalog
//! sync showing them gone), the same stores are cleared for **only** what was
//! lost: [`Loss`], [`purge_connection`] and [`purge_databases`]. Everything
//! else of the company stays. The full purge stays for the end of the whole
//! access (user disabled or deleted, token refused, sign-out, other account).

use chrono::{DateTime, Utc};
use dbine_core::purge::Databases;
use dbine_core::{ExplorerCache, StateStore};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use crate::state::AppState;

/// How long the company's data stays usable when DBine Enterprise cannot be
/// reached: the last SUCCESSFUL validation must be younger than this. A
/// constant now; it can become a company setting later (the catalog's
/// `settings`, next to `explorer_cache`).
pub const OFFLINE_GRACE: Duration = Duration::from_secs(24 * 3600);

/// How often the access is validated while a company session is open, and
/// while none is.
pub const CHECK_WITH_SESSIONS: Duration = Duration::from_secs(60);
pub const CHECK_IDLE: Duration = Duration::from_secs(600);

/// What ended the access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The user signed out.
    SignOut,
    /// The server refused the token.
    SessionLost,
    /// The server said so (a revocation event, a 401/403 that held).
    Revoked,
    /// Another person or server signed in on this machine.
    OtherAccount,
    /// Managed data from a session that ended without signing out.
    Leftovers,
    /// The server couldn't be reached for longer than [`OFFLINE_GRACE`].
    OfflineTooLong,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::SignOut => "sign_out",
            Why::SessionLost => "session_lost",
            Why::Revoked => "revoked",
            Why::OtherAccount => "other_account",
            Why::Leftovers => "leftovers",
            Why::OfflineTooLong => "offline_too_long",
        }
    }

    /// Whether the person is told why (they did not ask for it).
    pub fn tells_the_user(self) -> bool {
        matches!(self, Why::SessionLost | Why::Revoked | Why::OfflineTooLong)
    }

    /// What the UI tells the person (Spanish, like every backend message).
    pub fn message(self) -> &'static str {
        match self {
            Why::OfflineTooLong => "no se pudo verificar tu acceso a DBine Enterprise en las últimas 24 horas: se cerraron las conexiones de la empresa y se borraron sus datos locales",
            _ => "tu acceso a DBine Enterprise terminó: se cerraron las conexiones de la empresa y se borraron sus datos locales",
        }
    }
}

/// Bumped by every purge: a background task that reads company connections
/// remembers it when it starts and stops when it changes.
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[allow(dead_code)] // for the background tasks that read company connections
pub fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

/// Whether the last successful validation is too old to keep the data while
/// the server can't be reached. Never validated: expired.
pub fn grace_expired(last_ok: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    match last_ok {
        None => true,
        Some(t) => {
            now.signed_duration_since(t)
                >= chrono::Duration::from_std(OFFLINE_GRACE).unwrap_or(chrono::Duration::days(1))
        }
    }
}

/// The notification kinds that end the person's whole access (not a single
/// grant: `grant.revoked` only changes the catalog).
pub fn kind_ends_access(kind: &str) -> bool {
    matches!(kind, "session.revoked" | "access.revoked")
}

/// What an HTTP status on a call to DBine Enterprise or to the gateway says
/// about the session.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The token is no good: the session is lost.
    Ended,
    /// Refused, but it can be about one thing: ask the server before acting.
    Confirm,
    /// Nothing about the session.
    Not,
}

pub fn refusal(status: u16) -> Refusal {
    match status {
        401 => Refusal::Ended,
        403 => Refusal::Confirm,
        _ => Refusal::Not,
    }
}

/// What the stores that need no app hold of the company, gone. Returns the
/// ids of the connections that were the company's.
pub fn purge_stores(store: &StateStore, cache: Option<&ExplorerCache>) -> Vec<String> {
    let mut ids = match store.purge_company_data() {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("purging the company's state: {e}");
            Vec::new()
        }
    };
    if let Some(cache) = cache {
        if let Err(e) = cache.forget_prefix(dbine_core::purge::COMPANY_PREFIX) {
            tracing::warn!("purging the company's explorer cache: {e}");
        }
        for id in &ids {
            let _ = cache.forget_connection(id);
        }
    }
    crate::commands::top_statements::forget_company();
    ids.sort();
    ids
}

/// Everything: sessions and memory first (so nothing reads while the rows go),
/// then the stores, the results, the index and the gateway's drivers.
/// Idempotent; without an app state (tests, early start) only the store goes.
pub async fn purge_company_data(store: &StateStore, state: Option<&AppState>) -> Vec<String> {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    record_loss(store, true, &[], &[]);
    // The ids before the rows go: the managed ones, to close their sessions.
    let managed: Vec<String> = store
        .list_managed_connections()
        .map(|rows| rows.into_iter().map(|c| c.id).collect())
        .unwrap_or_default();
    let mut ids = managed;
    if let Some(state) = state {
        ids.extend(state.forget_company_memory(&ids));
    }
    super::gateway::forget_drivers();
    crate::commands::cross::forget_company();
    ids.extend(purge_stores(store, state.and_then(|s| s.cache.get())));
    if let Err(e) = crate::results_store::purge_company().await {
        tracing::warn!("purging the company's results: {e}");
    }
    ids.sort();
    ids.dedup();
    ids
}

/// What the person lost of the company's access when they keep the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loss {
    /// A whole managed connection (`ent-<profile>`).
    Whole(String),
    /// Some databases of one managed connection: the `named` ones, and (when
    /// `keep` is given) every database not in `keep`.
    Databases {
        connection_id: String,
        named: Vec<String>,
        keep: Option<Vec<String>>,
    },
}

/// What a managed connection reaches: `None` every database, else a list.
pub type Reach = BTreeMap<String, Option<Vec<String>>>;

/// What the server's `access.narrowed` event says was lost (its `lost`
/// list, see docs/events.md). Anything unreadable is skipped: the catalog
/// sync that follows corrects it.
pub fn losses_from_event(data: &Value) -> Vec<Loss> {
    let list = |v: &Value| -> Option<Vec<String>> {
        v.as_array().map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
    };
    let mut out = Vec::new();
    for l in data["lost"].as_array().into_iter().flatten() {
        let Some(profile) = l["profile_id"].as_str().filter(|p| !p.is_empty()) else {
            continue;
        };
        let id = super::connection_id(profile);
        match list(&l["databases"]) {
            None => out.push(Loss::Whole(id)),
            Some(named) => {
                let keep = list(&l["kept"]);
                if !named.is_empty() || keep.is_some() {
                    out.push(Loss::Databases {
                        connection_id: id,
                        named,
                        keep,
                    });
                }
            }
        }
    }
    out
}

/// What is lost going from the catalog DBine had to the one the server
/// sends now: the safety net behind the event (a missed one ends in the same
/// purge at the next sync). `leftovers` are connections with data stored and
/// in neither catalog.
pub fn losses_from_catalogs(before: &Reach, after: &Reach, leftovers: &[String]) -> Vec<Loss> {
    let mut out = Vec::new();
    for (id, was) in before {
        match (was, after.get(id)) {
            (_, None) => out.push(Loss::Whole(id.clone())),
            (_, Some(None)) => {}
            (None, Some(Some(kept))) => out.push(Loss::Databases {
                connection_id: id.clone(),
                named: Vec::new(),
                keep: Some(kept.clone()),
            }),
            (Some(was), Some(Some(kept))) => {
                let named: Vec<String> =
                    was.iter().filter(|d| !kept.contains(d)).cloned().collect();
                if !named.is_empty() {
                    out.push(Loss::Databases {
                        connection_id: id.clone(),
                        named,
                        keep: Some(kept.clone()),
                    });
                }
            }
        }
    }
    for id in leftovers {
        if !before.contains_key(id) && !after.contains_key(id) {
            out.push(Loss::Whole(id.clone()));
        }
    }
    out
}

/// What the stores that need no app hold of one loss, gone (state and
/// explorer cache). Idempotent and best effort, like the full purge.
pub fn purge_loss_stores(store: &StateStore, cache: Option<&ExplorerCache>, loss: &Loss) {
    match loss {
        Loss::Whole(id) => {
            crate::commands::top_statements::forget(id);
            if let Err(e) = store.purge_connection_data(id) {
                tracing::warn!("purging {id}: {e}");
            }
            if let Some(cache) = cache {
                let _ = cache.forget_connection(id);
            }
        }
        Loss::Databases {
            connection_id,
            named,
            keep,
        } => {
            // One file for all its databases.
            crate::commands::top_statements::forget(connection_id);
            if !named.is_empty() {
                if let Err(e) = store.purge_database_data(connection_id, Databases::Named(named)) {
                    tracing::warn!("purging databases of {connection_id}: {e}");
                }
            }
            if let Some(keep) = keep {
                if let Err(e) = store.purge_database_data(connection_id, Databases::AllBut(keep)) {
                    tracing::warn!("purging databases of {connection_id}: {e}");
                }
            }
            if let Some(cache) = cache {
                let _ = cache.forget_databases(connection_id, named, keep.as_deref());
            }
        }
    }
}

/// One whole company connection goes: its sessions and memory first, then
/// its rows, cache, index entries and results. Every other connection stays.
pub async fn purge_connection(store: &StateStore, state: Option<&AppState>, id: &str) {
    if let Some(state) = state {
        state.forget_connection_memory(id);
    }
    crate::commands::cross::forget_connection(id);
    purge_loss_stores(
        store,
        state.and_then(|s| s.cache.get()),
        &Loss::Whole(id.to_string()),
    );
    if let Err(e) = crate::results_store::purge_connection(id).await {
        tracing::warn!("purging the results of {id}: {e}");
    }
}

/// Some databases of one company connection go (sessions on them, cache,
/// saved data, kept lists); the connection and its other databases stay.
pub fn purge_databases(
    store: &StateStore,
    state: Option<&AppState>,
    connection_id: &str,
    named: &[String],
    keep: Option<&[String]>,
) {
    if let Some(state) = state {
        state.forget_database_memory(connection_id, named, keep);
    }
    crate::commands::cross::forget_connection(connection_id);
    purge_loss_stores(
        store,
        state.and_then(|s| s.cache.get()),
        &Loss::Databases {
            connection_id: connection_id.to_string(),
            named: named.to_vec(),
            keep: keep.map(<[String]>::to_vec),
        },
    );
}

/// Where [`PendingLoss`] is kept (machine-local, never backed up).
const PENDING_LOSS: &str = "local.enterprise_window_loss";

/// One change of the pending loss at a time.
static PENDING: Mutex<()> = Mutex::new(());

/// What the window still has to forget (its AI chats and tabs). The events
/// are sent once, and a purge at startup can send them before any window
/// listens: this stays until a window says it forgot it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PendingLoss {
    /// Changes with every loss added, so acknowledging an older one keeps it.
    pub id: String,
    /// The whole access ended.
    pub all: bool,
    /// As in the `enterprise-narrowed` event.
    #[serde(default)]
    pub connections: Vec<String>,
    #[serde(default)]
    pub databases: Vec<Value>,
}

pub fn pending_loss(store: &StateStore) -> Option<PendingLoss> {
    store
        .get_setting(PENDING_LOSS)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
}

/// Adds a loss to what is pending: several are merged, none replaces another.
pub fn record_loss(store: &StateStore, all: bool, connections: &[String], databases: &[Value]) {
    if !all && connections.is_empty() && databases.is_empty() {
        return;
    }
    let _g = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let mut p = pending_loss(store).unwrap_or_default();
    p.id = uuid::Uuid::new_v4().to_string();
    p.all |= all;
    p.connections.extend_from_slice(connections);
    p.databases.extend_from_slice(databases);
    let saved = serde_json::to_value(&p)
        .map_err(|e| e.to_string())
        .and_then(|v| {
            store
                .set_setting(PENDING_LOSS, Some(&v))
                .map_err(|e| e.to_string())
        });
    if let Err(e) = saved {
        tracing::warn!("keeping what the window has to forget: {e}");
    }
}

/// A window forgot loss `id`. A newer one (another `id`) stays.
pub fn ack_loss(store: &StateStore, id: &str) {
    let _g = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    if pending_loss(store).is_some_and(|p| p.id == id) {
        if let Err(e) = store.set_setting(PENDING_LOSS, None) {
            tracing::warn!("clearing what the window had to forget: {e}");
        }
    }
}

/// Applies each loss. Returns what the window has to forget too (see the
/// `enterprise-narrowed` event), also kept as [`PendingLoss`].
pub async fn apply_losses(store: &StateStore, state: Option<&AppState>, losses: &[Loss]) -> Value {
    // Recorded before anything goes: once the rows are updated the loss
    // can't be computed again.
    let mut gone = Vec::new();
    let mut parts = Vec::new();
    for l in losses {
        match l {
            Loss::Whole(id) => gone.push(id.clone()),
            Loss::Databases {
                connection_id,
                named,
                keep,
            } => parts.push(serde_json::json!({
                "connection_id": connection_id, "databases": named, "keep": keep,
            })),
        }
    }
    record_loss(store, false, &gone, &parts);
    let mut connections = Vec::new();
    let mut databases = Vec::new();
    for l in losses {
        match l {
            Loss::Whole(id) => {
                purge_connection(store, state, id).await;
                connections.push(id.clone());
            }
            Loss::Databases {
                connection_id,
                named,
                keep,
            } => {
                purge_databases(store, state, connection_id, named, keep.as_deref());
                databases.push(serde_json::json!({
                    "connection_id": connection_id, "databases": named, "keep": keep,
                }));
            }
        }
    }
    serde_json::json!({ "connections": connections, "databases": databases })
}

/// Whether `database` is one the loss reaches. An empty one (the connection's
/// default, not named) counts: it can be the one that was removed.
pub fn database_goes(database: &str, named: &[String], keep: Option<&[String]>) -> bool {
    database.is_empty()
        || named.iter().any(|d| d == database)
        || keep.is_some_and(|k| !k.iter().any(|d| d == database))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_core::cache::kinds;
    use dbine_core::SavedConnection;
    use dbine_driver::ConnectionConfig;

    fn conn(id: &str) -> SavedConnection {
        SavedConnection {
            id: id.into(),
            name: id.into(),
            color: None,
            config: ConnectionConfig::default(),
            save_password: false,
            folder_id: None,
            tags: Vec::new(),
            mcp_level: None,
            updated_at: String::new(),
        }
    }

    #[test]
    fn the_grace_is_counted_from_the_last_successful_validation() {
        let now = Utc::now();
        let h = |n: i64| now - chrono::Duration::hours(n);
        assert!(!grace_expired(Some(h(1)), now));
        assert!(!grace_expired(Some(h(23)), now));
        assert!(grace_expired(Some(h(24)), now));
        assert!(grace_expired(Some(h(48)), now));
        assert!(grace_expired(None, now), "never validated: no grace");
    }

    #[test]
    fn only_a_revocation_of_the_whole_access_ends_it() {
        assert!(kind_ends_access("session.revoked"));
        assert!(kind_ends_access("access.revoked"));
        assert!(!kind_ends_access("grant.revoked"));
        assert!(!kind_ends_access("session.ended"));
        assert!(!kind_ends_access("catalog.changed"));
    }

    #[test]
    fn a_401_ends_the_session_a_403_is_confirmed_and_the_rest_is_not_about_it() {
        assert_eq!(refusal(401), Refusal::Ended);
        assert_eq!(refusal(403), Refusal::Confirm);
        for s in [200, 404, 429, 500, 502, 503] {
            assert_eq!(refusal(s), Refusal::Not, "{s}");
        }
    }

    #[test]
    fn only_an_access_that_ended_on_its_own_is_explained() {
        assert!(!Why::SignOut.tells_the_user());
        assert!(!Why::OtherAccount.tells_the_user());
        assert!(!Why::Leftovers.tells_the_user());
        for w in [Why::SessionLost, Why::Revoked, Why::OfflineTooLong] {
            assert!(w.tells_the_user());
        }
    }

    #[test]
    fn the_message_says_why_and_what_was_deleted() {
        for w in [Why::SessionLost, Why::Revoked] {
            assert!(w.message().contains("se borraron sus datos locales"));
        }
        assert!(Why::OfflineTooLong.message().contains("24 horas"));
    }

    #[test]
    fn the_stores_lose_the_company_and_keep_a_normal_connection() {
        let store = StateStore::open_in_memory().unwrap();
        let cache = ExplorerCache::open_in_memory().unwrap();
        store.save_connection(&conn("c1")).unwrap();
        store.set_managed_connections(&[conn("ent-x")]).unwrap();
        for id in ["c1", "ent-x"] {
            for kind in [
                kinds::DATABASES,
                kinds::OBJECTS,
                kinds::COLUMNS,
                "lineage",
                "lineage_sources",
            ] {
                cache.put(id, "db", kind, "i", "{}").unwrap();
            }
        }
        let ids = purge_stores(&store, Some(&cache));
        assert_eq!(ids, vec!["ent-x".to_string()]);
        assert!(store.list_managed_connections().unwrap().is_empty());
        assert!(store.get_connection("c1").unwrap().is_some());
        assert_eq!(cache.forget_prefix("ent-").unwrap(), 0);
        assert!(cache.get("c1", "db", "lineage", "i").unwrap().is_some());
        // Twice, and with no cache: nothing breaks.
        assert!(purge_stores(&store, None).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_memory_loses_the_company_and_keeps_a_normal_connection() {
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        state.store.save_connection(&conn("c1")).unwrap();
        state
            .store
            .set_managed_connections(&[conn("ent-x")])
            .unwrap();
        let cache = ExplorerCache::open_in_memory().unwrap();
        cache.put("ent-x", "db", "lineage", "i", "{}").unwrap();
        cache.put("c1", "db", "lineage", "i", "{}").unwrap();
        let _ = state.cache.set(cache);
        for id in ["ent-x", "ent-typed", "c1"] {
            state.typed_secrets.insert(
                id.into(),
                [("password".to_string(), "s".to_string())].into(),
            );
            state.keychain_cache.insert(
                id.into(),
                [("password".to_string(), "s".to_string())].into(),
            );
        }
        state.sessions.insert("a".into(), entry("ent-x"));
        state.sessions.insert("b".into(), entry("c1"));
        let before = generation();
        let ids = purge_company_data(&state.store, Some(&state)).await;
        assert!(generation() > before);
        assert!(ids.contains(&"ent-x".to_string()));
        assert!(ids.contains(&"ent-typed".to_string()));
        assert!(!ids.contains(&"c1".to_string()));
        assert_eq!(state.sessions.len(), 1);
        assert!(state.sessions.get("b").is_some());
        assert!(state.typed_secrets.get("ent-x").is_none());
        assert!(state.typed_secrets.get("ent-typed").is_none());
        assert!(state.typed_secrets.get("c1").is_some());
        assert!(state.keychain_cache.get("ent-typed").is_none());
        assert!(state.keychain_cache.get("c1").is_some());
        let cache = state.cache.get().unwrap();
        assert!(cache.get("ent-x", "db", "lineage", "i").unwrap().is_none());
        assert!(cache.get("c1", "db", "lineage", "i").unwrap().is_some());
        assert!(state.store.list_managed_connections().unwrap().is_empty());
        // Idempotent.
        assert!(purge_company_data(&state.store, Some(&state))
            .await
            .is_empty());
    }

    use crate::state::{meta_key, SessionEntry};
    use dbine_driver::{async_trait, ColumnInfo, DbObject, ObjectRef, QueryOutcome, Session};
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use tokio::sync::{Mutex, Notify};

    struct Idle;

    #[async_trait]
    impl Session for Idle {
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
            _: &str,
            _: usize,
            _: &mut QueryOutcome,
        ) -> dbine_driver::Result<()> {
            unimplemented!()
        }
    }

    fn entry(connection: &str) -> Arc<SessionEntry> {
        entry_in(connection, "d")
    }

    fn entry_in(connection: &str, database: &str) -> Arc<SessionEntry> {
        Arc::new(SessionEntry {
            connection_id: connection.into(),
            database: database.into(),
            session: Mutex::new(Box::new(Idle)),
            cancel: Notify::new(),
            cancelled: Default::default(),
            interrupter: None,
            autocommit: AtomicBool::new(true),
            switched_to: Default::default(),
            process_id: Default::default(),
        })
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_event_says_what_was_lost() {
        let data = serde_json::json!({ "reason": "grant_revoked", "lost": [
            { "connection_id": "c1", "profile_id": "p1", "databases": null, "kept": null },
            { "connection_id": "c2", "profile_id": "p2", "databases": ["d1"], "kept": ["d2"] },
            { "connection_id": "c2", "profile_id": "p3", "databases": [], "kept": ["d3"] },
            { "connection_id": "c2", "profile_id": "", "databases": null },
            { "connection_id": "c2", "profile_id": "p4", "databases": [], "kept": null },
        ]});
        assert_eq!(
            losses_from_event(&data),
            vec![
                Loss::Whole("ent-p1".into()),
                Loss::Databases {
                    connection_id: "ent-p2".into(),
                    named: strings(&["d1"]),
                    keep: Some(strings(&["d2"]))
                },
                Loss::Databases {
                    connection_id: "ent-p3".into(),
                    named: vec![],
                    keep: Some(strings(&["d3"]))
                },
            ]
        );
        assert!(losses_from_event(&serde_json::json!({})).is_empty());
    }

    #[test]
    fn a_catalog_that_lost_something_says_what() {
        let reach = |items: &[(&str, Option<&[&str]>)]| -> Reach {
            items
                .iter()
                .map(|(id, d)| (id.to_string(), d.map(strings)))
                .collect()
        };
        let before = reach(&[
            ("ent-a", Some(&["d1", "d2"])),
            ("ent-b", None),
            ("ent-c", None),
            ("ent-d", Some(&["x"])),
        ]);
        let after = reach(&[
            ("ent-a", Some(&["d2"])),
            ("ent-b", Some(&["d9"])),
            ("ent-d", None),
        ]);
        let losses = losses_from_catalogs(&before, &after, &strings(&["ent-old", "ent-b"]));
        assert_eq!(
            losses,
            vec![
                Loss::Databases {
                    connection_id: "ent-a".into(),
                    named: strings(&["d1"]),
                    keep: Some(strings(&["d2"]))
                },
                Loss::Databases {
                    connection_id: "ent-b".into(),
                    named: vec![],
                    keep: Some(strings(&["d9"]))
                },
                Loss::Whole("ent-c".into()),
                Loss::Whole("ent-old".into()),
            ]
        );
        assert!(losses_from_catalogs(&before, &before, &[]).is_empty());
    }

    /// The events are one-time and a startup purge can send them before the
    /// window listens: what was lost stays until a window acknowledges it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_loss_nobody_heard_stays_until_the_window_acknowledges_it() {
        let store = StateStore::open_in_memory().unwrap();
        assert!(pending_loss(&store).is_none());
        apply_losses(&store, None, &[]).await;
        assert!(pending_loss(&store).is_none(), "nothing lost, nothing kept");

        apply_losses(&store, None, &[Loss::Whole("ent-a".into())]).await;
        let first = pending_loss(&store).unwrap();
        apply_losses(
            &store,
            None,
            &[Loss::Databases {
                connection_id: "ent-b".into(),
                named: strings(&["d1"]),
                keep: None,
            }],
        )
        .await;
        let both = pending_loss(&store).unwrap();
        assert_eq!(both.connections, strings(&["ent-a"]));
        assert_eq!(both.databases[0]["connection_id"], "ent-b");
        assert!(!both.all);
        // The window forgot only the first one: the newer one stays.
        ack_loss(&store, &first.id);
        assert!(pending_loss(&store).is_some());

        purge_company_data(&store, None).await;
        let all = pending_loss(&store).unwrap();
        assert!(all.all, "kept through the purge of the state");
        ack_loss(&store, &all.id);
        assert!(pending_loss(&store).is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_database_a_connection_and_everything_go_each_at_its_own_size() {
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        let store = &state.store;
        store.save_connection(&conn("c1")).unwrap();
        store
            .set_managed_connections(&[conn("ent-a"), conn("ent-b")])
            .unwrap();
        let cache = ExplorerCache::open_in_memory().unwrap();
        for id in ["ent-a", "ent-b", "c1"] {
            cache
                .put(id, "", kinds::DATABASES, "", r#"["d1","d2"]"#)
                .unwrap();
            for d in ["d1", "d2"] {
                cache.put(id, d, kinds::OBJECTS, "", "[]").unwrap();
                cache.put(id, d, "lineage", "i", "{}").unwrap();
                store
                    .save_query(&dbine_core::SavedQuery {
                        id: format!("q-{id}-{d}"),
                        connection_id: id.into(),
                        database: d.into(),
                        name: "q".into(),
                        sql: "SELECT 1".into(),
                        updated_at: String::new(),
                        last_run_at: None,
                    })
                    .unwrap();
                state
                    .sessions
                    .insert(format!("s-{id}-{d}"), entry_in(id, d));
                state.object_lists.insert(
                    meta_key(id, d),
                    (std::time::Instant::now(), Arc::new(Vec::new())),
                );
            }
            state.typed_secrets.insert(id.into(), Default::default());
        }
        let _ = state.cache.set(cache);
        let cache = state.cache.get().unwrap();
        let queries = |id: &str| {
            ["d1", "d2"]
                .iter()
                .map(|d| store.list_queries(id, d).map(|q| q.len()).unwrap_or(0))
                .sum::<usize>()
        };

        // Database d1 of ent-a: the rest stays.
        let sent = apply_losses(
            store,
            Some(&state),
            &[Loss::Databases {
                connection_id: "ent-a".into(),
                named: strings(&["d1"]),
                keep: Some(strings(&["d2"])),
            }],
        )
        .await;
        assert_eq!(sent["databases"][0]["connection_id"], "ent-a");
        assert!(state.sessions.get("s-ent-a-d1").is_none());
        assert!(state.sessions.get("s-ent-a-d2").is_some());
        assert!(state.sessions.get("s-ent-b-d1").is_some());
        assert!(state.sessions.get("s-c1-d1").is_some());
        assert!(state.object_lists.get(&meta_key("ent-a", "d1")).is_none());
        assert!(state.object_lists.get(&meta_key("ent-a", "d2")).is_some());
        assert!(cache
            .get("ent-a", "d1", kinds::OBJECTS, "")
            .unwrap()
            .is_none());
        assert!(cache.get("ent-a", "d1", "lineage", "i").unwrap().is_none());
        assert!(cache
            .get("ent-a", "d2", kinds::OBJECTS, "")
            .unwrap()
            .is_some());
        assert!(cache
            .get("ent-b", "d1", kinds::OBJECTS, "")
            .unwrap()
            .is_some());
        assert_eq!(queries("ent-a"), 1);
        assert_eq!(queries("ent-b"), 2);
        assert!(state.typed_secrets.get("ent-a").is_some());
        assert!(store.get_connection("ent-a").unwrap().is_some());

        // The whole connection ent-a: ent-b and the normal one stay.
        let sent = apply_losses(store, Some(&state), &[Loss::Whole("ent-a".into())]).await;
        assert_eq!(sent["connections"], serde_json::json!(["ent-a"]));
        assert!(state.sessions.iter().all(|e| e.connection_id != "ent-a"));
        assert!(state.typed_secrets.get("ent-a").is_none());
        assert!(state.typed_secrets.get("ent-b").is_some());
        assert!(cache
            .get("ent-a", "d2", kinds::OBJECTS, "")
            .unwrap()
            .is_none());
        assert!(cache
            .get("ent-b", "d2", kinds::OBJECTS, "")
            .unwrap()
            .is_some());
        assert_eq!(queries("ent-a"), 0);
        assert_eq!(queries("ent-b"), 2);
        assert!(store.get_connection("ent-a").unwrap().is_none());
        assert!(store.get_connection("ent-b").unwrap().is_some());

        // The user gone: everything of the company, nothing of c1.
        purge_company_data(store, Some(&state)).await;
        assert!(state.sessions.iter().all(|e| e.connection_id == "c1"));
        assert_eq!(queries("ent-b"), 0);
        assert_eq!(queries("c1"), 2);
        assert!(cache
            .get("ent-b", "d1", kinds::OBJECTS, "")
            .unwrap()
            .is_none());
        assert!(cache.get("c1", "d1", kinds::OBJECTS, "").unwrap().is_some());
        assert!(store.get_connection("c1").unwrap().is_some());
    }
}
