//! The AI-approval rule (docs/ai-assistant.md, "Approvals"): one setting,
//! Settings › AI › "Pedir aprobación antes de que la IA cambie datos o
//! estructura", for every AI that reaches the databases through DBine's
//! tools: the chat assistant, MCP clients and the scheduled tasks' agent
//! step.
//!
//! On (the default), each write and each read the server can't enforce as
//! read-only waits for the user's yes. Off, they run without asking: it's
//! the user's decision. Either way they go through the same tools and the
//! same MCP activity log; only the question is skipped. A read-only
//! connection and the `prod` tag still cap the AI at reading, and MCP's
//! per-connection level still applies to MCP clients.
//!
//! A company can lock it on (DBine Enterprise's `require_ai_approval`).
//! The lock is also written to the saved setting, so the scheduler's runs
//! (`dbine --run-task`, without Enterprise's session) keep it.
//!
//! Machine-local (`local.` prefix): a cloud backup never turns it off on
//! another computer.

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::StateStore;
use serde::Serialize;

pub const SETTING: &str = "local.ai.require_approval";
/// The company setting (DBine Enterprise's catalog) that locks it on.
pub const ENTERPRISE_SETTING: &str = "require_ai_approval";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ApprovalSetting {
    /// Writes (and reads the server can't enforce) wait for the user.
    pub required: bool,
    /// The company requires it: it can't be turned off.
    pub locked: bool,
}

/// Whether the company signed in to requires approvals.
pub fn locked() -> bool {
    crate::enterprise::get().is_ok_and(|e| e.allows(ENTERPRISE_SETTING))
}

/// The saved choice: on unless the user turned it off.
pub fn saved(store: &StateStore) -> bool {
    store
        .get_setting(SETTING)
        .ok()
        .flatten()
        .and_then(|v| v.as_bool())
        .unwrap_or(true)
}

/// The setting as it applies, given whether the company locks it.
pub fn resolve(store: &StateStore, locked: bool) -> ApprovalSetting {
    ApprovalSetting {
        required: locked || saved(store),
        locked,
    }
}

/// Whether the AI must wait for the user's approval now. A lock seen here
/// is also saved, so a run without Enterprise's session keeps it.
pub fn required(state: &AppState) -> bool {
    let locked = locked();
    if locked && !saved(&state.store) {
        keep_locked(&state.store);
    }
    resolve(&state.store, locked).required
}

pub fn current(state: &AppState) -> ApprovalSetting {
    resolve(&state.store, locked())
}

/// The company requires approvals: the saved setting goes back on.
pub fn keep_locked(store: &StateStore) {
    if let Err(e) = store.set_setting(SETTING, Some(&serde_json::Value::Bool(true))) {
        tracing::warn!("could not save the AI approval lock: {e}");
    }
}

/// Save the user's choice; turning it off is refused while the company
/// requires it.
pub fn set(store: &StateStore, locked: bool, required: bool) -> CommandResult<ApprovalSetting> {
    if locked && !required {
        return Err(CommandError::BadRequest(
            "la empresa exige aprobar los cambios de la IA: no se puede desactivar".into(),
        ));
    }
    store.set_setting(SETTING, Some(&serde_json::Value::Bool(required)))?;
    Ok(resolve(store, locked))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_approval_setting_defaults_on_and_the_lock_wins() {
        let store = StateStore::open_in_memory().unwrap();
        // Nothing saved: on.
        assert_eq!(
            resolve(&store, false),
            ApprovalSetting {
                required: true,
                locked: false
            }
        );
        // The user turns it off, and back on.
        assert!(!set(&store, false, false).unwrap().required);
        assert!(!saved(&store));
        assert!(set(&store, false, true).unwrap().required);
        set(&store, false, false).unwrap();
        // A company lock: on whatever was saved, and it can't be turned off.
        assert_eq!(
            resolve(&store, true),
            ApprovalSetting {
                required: true,
                locked: true
            }
        );
        assert!(set(&store, true, false).is_err());
        assert!(!saved(&store), "the refused change saved nothing");
        // The lock is written down for runs without Enterprise's session.
        keep_locked(&store);
        assert!(saved(&store) && resolve(&store, false).required);
    }
}
