//! The system notification when a long editor query ends while DBine isn't
//! in front (docs/query-editor.md, "Notice when a long query ends").
//!
//! It says where the query ran and how long it took, never what: no SQL,
//! no server error message (they often quote the statement or its values)
//! and no data. The same threshold decides which runs the paired phones
//! list in their "Actividad" (link.rs).

use crate::state::AppState;
use dbine_core::StateStore;
use serde_json::Value;
use std::time::Duration;

/// Settings › General › "Avisar cuando termina una consulta larga" (bool).
pub const NOTICE_SETTING: &str = "query.longNotice";
/// Its threshold, in seconds.
pub const SECS_SETTING: &str = "query.longNoticeSecs";
pub const DEFAULT_SECS: u64 = 10;
/// A day: more than that is taken as a day.
const MAX_SECS: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LongQuery {
    /// The desktop notice is on.
    pub notify: bool,
    /// A run at least this long counts as long (the notice and the phones).
    pub threshold: Duration,
}

/// Not a bool: on. Not a number in 1..=86_400 (fractions floored, more capped): DEFAULT_SECS.
pub fn prefs_from(notify: Option<&Value>, secs: Option<&Value>) -> LongQuery {
    let notify = notify.and_then(Value::as_bool).unwrap_or(true);
    let secs = secs
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite() && *s >= 1.0)
        .map(|s| (s.floor() as u64).min(MAX_SECS))
        .unwrap_or(DEFAULT_SECS);
    LongQuery {
        notify,
        threshold: Duration::from_secs(secs),
    }
}

/// The user's settings (unreadable ones: the defaults).
pub fn prefs(store: &StateStore) -> LongQuery {
    let get = |k: &str| store.get_setting(k).ok().flatten();
    prefs_from(get(NOTICE_SETTING).as_ref(), get(SECS_SETTING).as_ref())
}

/// No notice for this run: the user cancelled it, or the window that ran it
/// has the focus (or its focus can't be read).
pub fn quiet(cancelled: bool, focused: Option<bool>) -> bool {
    cancelled || focused.unwrap_or(true)
}

/// Spanish text (the sender translates it), or None: notices off, under the threshold, or `quiet`.
/// Failed = `out.error` set or `out.errors` not empty. Never the SQL, an error message or data.
pub fn notice(
    p: &LongQuery,
    elapsed: Duration,
    quiet: bool,
    connection: &str,
    out: &dbine_driver::QueryOutcome,
) -> Option<String> {
    if !p.notify || quiet || elapsed < p.threshold {
        return None;
    }
    let failed = out.error.is_some() || !out.errors.is_empty();
    Some(if failed {
        format!("La consulta falló en «{connection}»")
    } else {
        format!(
            "La consulta terminó en «{connection}» ({})",
            crate::link::took(elapsed.as_millis() as u64)
        )
    })
}

/// Title "DBine", body translated to the UI language, `notify::send` on its own thread.
pub fn send(state: &AppState, body: &str) {
    let lang = crate::tasks::i18n::ui_language(state);
    let body = crate::tasks::i18n::translate(&lang, body);
    // The OS tool can take a moment: never on the query's task.
    std::thread::spawn(move || crate::tasks::notify::send("DBine", &body));
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{QueryOutcome, ScriptError};
    use serde_json::json;

    #[test]
    fn prefs_are_read_leniently() {
        let p = |n: Option<Value>, s: Option<Value>| prefs_from(n.as_ref(), s.as_ref());
        assert_eq!(
            p(None, None),
            LongQuery {
                notify: true,
                threshold: Duration::from_secs(10)
            }
        );
        assert_eq!(
            p(Some(json!(false)), Some(json!(3))),
            LongQuery {
                notify: false,
                threshold: Duration::from_secs(3)
            }
        );
        for bad in [json!(0), json!(-5), json!(0.5), json!("x"), json!(null)] {
            assert_eq!(p(None, Some(bad)).threshold, Duration::from_secs(10));
        }
        assert_eq!(
            p(None, Some(json!(1e12))).threshold,
            Duration::from_secs(86_400)
        );
        assert!(p(Some(json!("no")), None).notify);
    }

    /// The user stopped it, or is looking at it: no notice.
    #[test]
    fn a_cancelled_run_or_its_window_in_front_is_quiet() {
        assert!(!quiet(false, Some(false)));
        assert!(quiet(true, Some(false)));
        assert!(quiet(false, Some(true)));
        // The focus unknown: no notice rather than a stray one.
        assert!(quiet(false, None));
    }

    #[test]
    fn notice_says_where_and_how_long_never_what() {
        let on = LongQuery {
            notify: true,
            threshold: Duration::from_secs(10),
        };
        let ok = QueryOutcome::default();
        let failed = QueryOutcome {
            error: Some("relation \"tarjetas\" does not exist: SELECT numero FROM tarjetas".into()),
            ..Default::default()
        };
        let errors = QueryOutcome {
            errors: vec![ScriptError {
                message: "4111 1111 1111 1111".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            notice(&on, Duration::from_secs(12), false, "Ventas prod", &ok).as_deref(),
            Some("La consulta terminó en «Ventas prod» (12 s)")
        );
        assert_eq!(
            notice(&on, Duration::from_secs(75), false, "Ventas prod", &failed).as_deref(),
            Some("La consulta falló en «Ventas prod»")
        );
        assert_eq!(
            notice(&on, Duration::from_secs(75), false, "A", &errors).as_deref(),
            Some("La consulta falló en «A»")
        );
        assert!(notice(&on, Duration::from_secs(10), false, "A", &ok).is_some());
        assert_eq!(
            notice(&on, Duration::from_millis(9_999), false, "A", &ok),
            None
        );
        assert_eq!(notice(&on, Duration::from_secs(12), true, "A", &ok), None);
        assert_eq!(
            notice(
                &LongQuery {
                    notify: false,
                    ..on
                },
                Duration::from_secs(12),
                false,
                "A",
                &ok
            ),
            None
        );
    }
}
