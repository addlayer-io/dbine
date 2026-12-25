//! How many installations are used each day: one request per day of use to
//! DBine's own counter (a Cloudflare Worker at telemetry.dbine.com), on by
//! default. The UI tells once what's sent and Configuración › General turns
//! it off; `DO_NOT_TRACK=1` or `DBINE_TELEMETRY=0` in the environment turn it
//! off for a whole machine (managed installs). What leaves is fixed here, not
//! by the caller: a random id that changes every day (so it can't be followed
//! from one day to the next and only keeps an installation from counting
//! twice in one day), the app version, the OS name and version, the UI
//! language and, on the first launch after installing, a mark saying so. The
//! country is derived by Cloudflare from the connection; the IP isn't read or
//! stored. No engine, module, feature or connection is reported. An app left
//! open for days sends again on the first use of each new day, once for all
//! its windows. What's sent is documented in docs/telemetry.md.

use crate::error::CommandResult;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const ENDPOINT: &str = "https://telemetry.dbine.com/api/v1/active";
/// Where today's random id is kept, so closing and reopening the app the same
/// day sends the same one (the counter drops it). This machine's, never synced.
const DAILY_KEY: &str = "local.telemetry.daily";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackEventArgs {
    /// Only `app_started` is sent; anything else is dropped.
    pub event: String,
    /// The first launch after installing, for `app_started`.
    #[serde(default)]
    pub first_run: Option<bool>,
    /// The UI language (`es`, `en`…).
    pub locale: String,
}

/// The last UTC day an `app_started` left, for all the windows together.
static LAST_SENT: Mutex<Option<chrono::NaiveDate>> = Mutex::new(None);

/// True the first time it's asked on `day` (and records it).
fn first_on(last: &mut Option<chrono::NaiveDate>, day: chrono::NaiveDate) -> bool {
    if *last == Some(day) {
        return false;
    }
    *last = Some(day);
    true
}

/// A random 32-hex id.
fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Today's id: the one saved for `day`, or a new one saved in its place.
fn daily_id(state: &crate::state::AppState, day: chrono::NaiveDate) -> String {
    let today = day.to_string();
    if let Ok(Some(v)) = state.store.get_setting(DAILY_KEY) {
        if v.get("day").and_then(Value::as_str) == Some(today.as_str()) {
            if let Some(id) = v.get("id").and_then(Value::as_str) {
                return id.to_string();
            }
        }
    }
    let id = new_id();
    let _ = state
        .store
        .set_setting(DAILY_KEY, Some(&json!({ "day": today, "id": id })));
    id
}

/// The language the counter accepts (`es`, `pt-BR`), or `und`.
fn clean_lang(locale: &str) -> String {
    let ok = {
        let mut parts = locale.splitn(2, '-');
        let a = parts.next().unwrap_or_default();
        let b = parts.next();
        a.len() == 2
            && a.chars().all(|c| c.is_ascii_lowercase())
            && b.is_none_or(|b| {
                (2..=4).contains(&b.len()) && b.chars().all(|c| c.is_ascii_alphabetic())
            })
    };
    if ok {
        locale.to_string()
    } else {
        "und".to_string()
    }
}

/// The request body: nothing but what docs/telemetry.md lists.
fn ping_body(id: &str, version: &str, lang: &str, first_run: bool) -> Value {
    let (os_name, os_version) = os();
    let mut os = format!("{os_name} {os_version}").trim().to_string();
    os.retain(|c| c.is_ascii_alphanumeric() || " ._-".contains(c));
    let mut body = json!({
        "id": id,
        "app": version,
        "os": os,
        "lang": clean_lang(lang),
    });
    if first_run {
        body["first"] = Value::Bool(true);
    }
    body
}

/// Count this installation for today, in the background. Failures (offline,
/// blocked) are dropped: telemetry never gets in the way.
#[tauri::command(rename_all = "camelCase")]
pub async fn track_event(app: tauri::AppHandle, args: TrackEventArgs) -> CommandResult<()> {
    use tauri::Manager;
    if args.event != "app_started" || disabled_by_env() || OPTED_OUT.load(Ordering::Relaxed) {
        return Ok(());
    }
    let day = chrono::Utc::now().date_naive();
    // Once a day for all the windows: the second one opened, or the first use
    // of the day in each, isn't another installation.
    if !first_on(
        &mut LAST_SENT.lock().unwrap_or_else(|e| e.into_inner()),
        day,
    ) {
        return Ok(());
    }
    let state = app.state::<crate::state::AppState>();
    let id = daily_id(&state, day);
    let body = ping_body(
        &id,
        &app.package_info().version.to_string(),
        &args.locale,
        args.first_run == Some(true),
    );
    post(body);
    Ok(())
}

/// Send the ping in the background, retrying while the network or the server fails.
fn post(body: Value) {
    tauri::async_runtime::spawn(async move {
        let mut waits = RETRY_MINUTES.iter();
        loop {
            let sent = client().post(ENDPOINT).json(&body).send().await;
            let Err(e) = sent.and_then(|r| r.error_for_status()) else {
                return;
            };
            // Logged (not shown): the only way to tell why a machine's events
            // never arrive (proxy, firewall, TLS). The request carries nothing
            // identifying, and neither does the error. The whole chain:
            // "error sending request" alone hides the cause.
            let mut why = e.to_string();
            let mut src = std::error::Error::source(&e);
            while let Some(s) = src {
                why.push_str(": ");
                why.push_str(&s.to_string());
                src = s.source();
            }
            match retryable(e.status()).then(|| waits.next()).flatten() {
                Some(&minutes) => {
                    tracing::warn!("telemetry event not sent, retrying in {minutes} min: {why}");
                    tokio::time::sleep(Duration::from_secs(minutes * 60)).await;
                    // Turned off meanwhile (Configuración › General): it stays unsent.
                    if OPTED_OUT.load(Ordering::Relaxed) || disabled_by_env() {
                        return;
                    }
                }
                None => {
                    tracing::warn!("telemetry event not sent: {why}");
                    return;
                }
            }
        }
    });
}

/// Minutes to wait before each retry of an event the server or the network
/// failed (Fibonacci: 53 minutes in all, then it's dropped). The event keeps
/// its original timestamp.
const RETRY_MINUTES: &[u64] = &[1, 2, 3, 5, 8, 13, 21];

/// Worth retrying: no answer (offline, DNS, timeout), a server error, or the
/// server asking to slow down. Anything else (a bad key or event) won't
/// change by waiting.
fn retryable(status: Option<reqwest::StatusCode>) -> bool {
    status.is_none_or(|s| {
        s.is_server_error()
            || s == reqwest::StatusCode::TOO_MANY_REQUESTS
            || s == reqwest::StatusCode::REQUEST_TIMEOUT
    })
}

/// The user turned telemetry off during this run (`telemetry.consent` set to
/// `false`, see `commands::settings::set_setting`): pending retries stop.
pub(crate) static OPTED_OUT: AtomicBool = AtomicBool::new(false);

/// `DO_NOT_TRACK` (the common convention, any value but empty or `0`) or
/// `DBINE_TELEMETRY` set to `0`, `false` or `off`.
fn disabled_by_env() -> bool {
    let set = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_ascii_lowercase());
    set("DO_NOT_TRACK").is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
        || set("DBINE_TELEMETRY")
            .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "off" | "no"))
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default()
    })
}

/// OS name and version, read once.
pub(crate) fn os() -> (&'static str, &'static str) {
    static OS: OnceLock<(&'static str, String)> = OnceLock::new();
    let (name, version) = OS.get_or_init(|| (os_name(), os_version()));
    (name, version)
}

fn os_name() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    }
}

#[cfg(target_os = "macos")]
fn os_version() -> String {
    std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// `ver` prints "Microsoft Windows [Version 10.0.22631.4460]".
#[cfg(target_os = "windows")]
fn os_version() -> String {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("cmd")
        .args(["/C", "ver"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let text = out
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    text.rsplit(' ')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_end_matches(']')
        .to_string()
}

/// The distribution and its version, e.g. "ubuntu 24.04".
#[cfg(target_os = "linux")]
fn os_version() -> String {
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        release
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim_matches('"').to_string())
            .unwrap_or_default()
    };
    format!("{} {}", field("ID"), field("VERSION_ID"))
        .trim()
        .to_string()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn os_version() -> String {
    String::new()
}

#[cfg(test)]
mod feature_tests {
    use super::*;

    #[test]
    fn retries_follow_fibonacci_within_an_hour() {
        assert_eq!(RETRY_MINUTES, &[1, 2, 3, 5, 8, 13, 21]);
        assert!(RETRY_MINUTES.iter().sum::<u64>() <= 60);
    }

    #[test]
    fn only_server_network_and_rate_limit_failures_retry() {
        use reqwest::StatusCode;
        assert!(retryable(None), "offline, DNS or timeout");
        assert!(retryable(Some(StatusCode::SERVICE_UNAVAILABLE)));
        assert!(retryable(Some(StatusCode::INTERNAL_SERVER_ERROR)));
        assert!(retryable(Some(StatusCode::TOO_MANY_REQUESTS)));
        assert!(retryable(Some(StatusCode::REQUEST_TIMEOUT)));
        assert!(!retryable(Some(StatusCode::BAD_REQUEST)));
        assert!(!retryable(Some(StatusCode::UNAUTHORIZED)));
        assert!(!retryable(Some(StatusCode::NOT_FOUND)));
    }

    #[test]
    fn each_new_day_counts_again() {
        let d1 = chrono::NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let d2 = d1.succ_opt().unwrap();
        let mut last = None;
        assert!(first_on(&mut last, d1), "the day's first launch");
        assert!(!first_on(&mut last, d1), "another window, same day");
        assert!(
            first_on(&mut last, d2),
            "left open overnight: a new day counts"
        );
        assert!(!first_on(&mut last, d2));
    }

    #[test]
    fn the_request_carries_only_the_listed_fields() {
        let b = ping_body(&"ab".repeat(16), "1.10.1", "es", false);
        let mut keys: Vec<_> = b.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["app", "id", "lang", "os"]);
        let first = ping_body(&"ab".repeat(16), "1.10.1", "pt-BR", true);
        assert_eq!(first["first"], Value::Bool(true));
        assert_eq!(first.as_object().unwrap().len(), 5);
    }

    #[test]
    fn ids_are_random_32_hex_and_the_language_is_checked() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        assert_eq!(a.len(), 32);
        assert!(a
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(clean_lang("es"), "es");
        assert_eq!(clean_lang("pt-BR"), "pt-BR");
        assert_eq!(clean_lang("zh-Hans"), "zh-Hans");
        assert_eq!(clean_lang("select * from t"), "und");
        assert_eq!(clean_lang(""), "und");
    }
}
