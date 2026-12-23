//! Anonymous usage telemetry (Aptabase), on by default: the UI tells once
//! what's sent and Configuración › General turns it off; `DO_NOT_TRACK=1` or
//! `DBINE_TELEMETRY=0` in the environment turn it off for a whole machine
//! (managed installs). What can leave is fixed
//! here, not by the caller: the event name from a closed list, the engine id
//! of a connection (never host, user, database or queries), the workbench
//! module opened (a tab kind or side panel from a closed list), the feature
//! used (a closed list, plus the kind of AI provider for the assistant), the app version,
//! the OS name and version and the UI language, and on `app_started` whether
//! it's the first launch after installing. There is no install or user
//! id: Aptabase groups events by a random session that lives while the app is
//! used. The country is derived by Aptabase from the request; the IP isn't
//! stored. Each day of use counts like a launch: an app left open for days
//! sends `app_started` again on the first use of each new day, once for all
//! its windows. What's sent is documented in docs/telemetry.md.

use crate::error::CommandResult;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const APP_KEY: &str = "A-US-9260684417";
const INGEST_URL: &str = "https://us.aptabase.com/api/v0/events";
/// After this long without events, the next one starts a new session.
const SESSION_IDLE: Duration = Duration::from_secs(4 * 60 * 60);

/// The workbench modules `module_opened` can name: every tab kind of the UI
/// (`web/src/stores/tabs.ts`), the side panels that aren't tabs and the
/// dialogs the UI counts (`DialogModule` in `web/src/composables/
/// telemetry.ts`). One missing here is dropped without a trace, so tests
/// check each of them is listed.
const MODULES: &[&str] = &[
    "query",
    "object",
    "designer",
    "diagram",
    "monitor",
    "profiler",
    "migration",
    "connection",
    "compare",
    "configCompare",
    "dataCompare",
    "security",
    "backups",
    "indexes",
    "dependencies",
    "file",
    "fileDiff",
    "notebook",
    "queryBuilder",
    "search",
    "context",
    "health",
    "optimizer",
    "subset",
    "scheduledTask",
    "serverJob",
    "schedulerObject",
    "schedulerLog",
    // side panels
    "ai",
    "projects",
    "library",
    "history",
    "scheduled",
    "findInFiles",
    // dialogs
    "dockerDetect",
];

/// What `feature_used` can name: an action done, not a screen opened.
const FEATURES: &[&str] = &[
    "ai_message",
    "mcp_tool",
    "schema_sync",
    "data_sync",
    "migration_run",
    "multi_db_run",
    // A sample database connected, and the sample tour opened.
    "sample_opened",
    "sample_tour",
    // Connections imported from local containers (Docker).
    "docker_import",
];

/// The kind of AI provider an `ai_message` used (never the model or the text).
const PROVIDERS: &[&str] = &[
    "embedded",
    "ollama",
    "lm_studio",
    "claude_code",
    "codex",
    "openai",
    "anthropic",
    "azure_openai",
    "gemini",
    "xai",
    "openai_compatible",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackEventArgs {
    /// `app_started`, `connection_opened`, `module_opened` or `feature_used`.
    pub event: String,
    /// The driver id, for `connection_opened`.
    pub engine: Option<String>,
    /// The module, for `module_opened`.
    #[serde(default)]
    pub module: Option<String>,
    /// The feature, for `feature_used`.
    #[serde(default)]
    pub feature: Option<String>,
    /// The AI provider kind, for `feature_used` / `ai_message`.
    #[serde(default)]
    pub provider: Option<String>,
    /// The first launch after installing, for `app_started`.
    #[serde(default)]
    pub first_run: Option<bool>,
    /// The UI language (`es`, `en`…).
    pub locale: String,
}

/// What was already sent on one day: a new day forgets it, so each day of
/// use counts like a new launch.
struct SentToday {
    day: Option<chrono::NaiveDate>,
    keys: Vec<String>,
}

impl SentToday {
    const fn new() -> Self {
        Self {
            day: None,
            keys: Vec::new(),
        }
    }

    /// True the first time `key` comes on `day` (and records it).
    fn first(&mut self, day: chrono::NaiveDate, key: &str) -> bool {
        if self.day != Some(day) {
            self.day = Some(day);
            self.keys.clear();
        }
        if self.keys.iter().any(|k| k == key) {
            return false;
        }
        self.keys.push(key.to_string());
        true
    }
}

/// The events the backend dedups for every window together: `app_started`
/// (each window asks when it starts and on the first use of a new day) and
/// the features with no UI to send them from.
static SENT_TODAY: Mutex<SentToday> = Mutex::new(SentToday::new());

/// True the first time `key` is sent on this computer's current day.
fn first_today(key: &str) -> bool {
    let today = chrono::Local::now().date_naive();
    SENT_TODAY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .first(today, key)
}

/// `app_started`'s props: only the first-launch mark, and only when it is one.
fn app_started_props(first_run: Option<bool>) -> Map<String, Value> {
    let mut props = Map::new();
    if first_run == Some(true) {
        props.insert("first_run".into(), Value::Bool(true));
    }
    props
}

/// Send one event in the background. Failures (offline, blocked) are dropped:
/// telemetry never gets in the way.
#[tauri::command(rename_all = "camelCase")]
pub async fn track_event(app: tauri::AppHandle, args: TrackEventArgs) -> CommandResult<()> {
    if disabled_by_env() {
        return Ok(());
    }
    let mut props = Map::new();
    match args.event.as_str() {
        "feature_used" => match feature_props(args.feature.as_deref(), args.provider.as_deref()) {
            Some(p) => props = p,
            None => return Ok(()),
        },
        "app_started" => {
            // Once a day for all the windows: the second one opened, or the
            // first use of the day in each, isn't another user.
            if !first_today("app_started") {
                return Ok(());
            }
            props = app_started_props(args.first_run);
        }
        "connection_opened" => {
            let engine = args.engine.unwrap_or_default();
            if dbine_drivers::find(&engine).is_none() {
                return Ok(());
            }
            props.insert("engine".into(), Value::String(engine));
        }
        "module_opened" => {
            let module = args.module.unwrap_or_default();
            if !MODULES.contains(&module.as_str()) {
                return Ok(());
            }
            props.insert("module".into(), Value::String(module));
        }
        // Anything else isn't on the list: it never leaves.
        _ => return Ok(()),
    }
    post(
        &args.event,
        props,
        &args.locale,
        &app.package_info().version.to_string(),
    );
    Ok(())
}

/// `feature_used`'s props, or `None` when something isn't on the lists.
fn feature_props(feature: Option<&str>, provider: Option<&str>) -> Option<Map<String, Value>> {
    let feature = feature.filter(|f| FEATURES.contains(f))?;
    let mut props = Map::new();
    props.insert("feature".into(), Value::String(feature.into()));
    if feature == "ai_message" {
        let provider = provider.filter(|p| PROVIDERS.contains(p))?;
        props.insert("provider".into(), Value::String(provider.into()));
    }
    Some(props)
}

/// A feature used where there's no UI to send it from (the MCP server):
/// once per day, only when the user hasn't turned telemetry off.
pub fn track_backend_feature(state: &crate::state::AppState, feature: &'static str) {
    // Tests run the MCP server: they never report.
    if cfg!(test)
        || disabled_by_env()
        || state.store.get_setting("telemetry.consent").ok().flatten() == Some(Value::Bool(false))
    {
        return;
    }
    if !first_today(&format!("feature_used:{feature}")) {
        return;
    }
    if let Some(props) = feature_props(Some(feature), None) {
        post("feature_used", props, "", env!("CARGO_PKG_VERSION"));
    }
}

/// Send an event already checked against the lists, in the background.
fn post(event: &str, props: Map<String, Value>, locale: &str, version: &str) {
    let locale: String = locale
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(16)
        .collect();
    let (os_name, os_version) = os();
    let event = json!([{
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "sessionId": session_id(),
        "eventName": event,
        "systemProps": {
            "isDebug": cfg!(debug_assertions),
            "osName": os_name,
            "osVersion": os_version,
            "locale": locale,
            "appVersion": version,
            "sdkVersion": concat!("dbine@", env!("CARGO_PKG_VERSION")),
        },
        "props": props,
    }]);
    tauri::async_runtime::spawn(async move {
        let mut waits = RETRY_MINUTES.iter();
        loop {
            let sent = client()
                .post(INGEST_URL)
                .header("App-Key", APP_KEY)
                .json(&event)
                .send()
                .await;
            let Err(e) = sent.and_then(|r| r.error_for_status()) else {
                return;
            };
            // Logged (not shown): the only way to tell why a machine's events
            // never arrive (proxy, firewall, TLS). The event carries nothing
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

/// Aptabase's format: epoch seconds followed by 8 random digits.
fn session_id() -> String {
    static SESSION: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    let mut s = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    match s.as_mut() {
        Some((id, last)) if now.duration_since(*last) < SESSION_IDLE => {
            *last = now;
            id.clone()
        }
        _ => {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let random = u64::from_le_bytes(
                uuid::Uuid::new_v4().as_bytes()[..8]
                    .try_into()
                    .unwrap_or_default(),
            ) % 100_000_000;
            let id = (secs * 100_000_000 + random).to_string();
            *s = Some((id.clone(), now));
            id
        }
    }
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
    fn only_listed_features_and_providers_leave() {
        let p = feature_props(Some("schema_sync"), None).unwrap();
        assert_eq!(p.get("feature"), Some(&Value::String("schema_sync".into())));
        assert!(p.get("provider").is_none());
        // The sample databases: connected, and their tour opened.
        for f in ["sample_opened", "sample_tour"] {
            let p = feature_props(Some(f), None).unwrap();
            assert_eq!(p.get("feature"), Some(&Value::String(f.into())));
        }
        let p = feature_props(Some("ai_message"), Some("embedded")).unwrap();
        assert_eq!(p.get("provider"), Some(&Value::String("embedded".into())));
        assert!(
            feature_props(Some("ai_message"), Some("qwen2.5-coder-32b")).is_none(),
            "a model name never leaves"
        );
        assert!(feature_props(Some("ai_message"), None).is_none());
        // The API-key providers by their kind only (never the URL, the model or the key).
        for kind in dbine_ai::ProviderKind::API {
            let p = feature_props(Some("ai_message"), Some(kind.id())).unwrap();
            assert_eq!(p["provider"], kind.id());
        }
        assert!(feature_props(Some("ai_message"), Some("https://acme.openai.azure.com")).is_none());
        assert!(feature_props(Some("select * from people"), None).is_none());
        assert!(MODULES.contains(&"ai") && MODULES.contains(&"indexes"));
    }

    /// Every tab kind and side panel the UI reports must be on the list, or
    /// its use is dropped and never seen (notebooks, scheduled tasks, config
    /// compare… were, until 1.9.0).
    #[test]
    fn every_tab_kind_and_side_panel_is_a_module() {
        let tabs = include_str!("../../../web/src/stores/tabs.ts");
        let kinds: Vec<&str> = tabs
            .lines()
            .filter_map(|l| l.trim().strip_prefix("kind: '"))
            .filter_map(|rest| rest.split('\'').next())
            .collect();
        assert!(kinds.len() >= 28, "tab kinds read from tabs.ts: {kinds:?}");
        for kind in kinds {
            assert!(
                MODULES.contains(&kind),
                "tab kind `{kind}` isn't in MODULES"
            );
        }

        let ui = include_str!("../../../web/src/stores/ui.ts");
        let views = ui
            .lines()
            .find_map(|l| l.trim().strip_prefix("export type SidebarView ="))
            .expect("SidebarView in ui.ts");
        let views: Vec<&str> = views.split('\'').skip(1).step_by(2).collect();
        assert!(views.contains(&"explorer") && views.len() >= 5, "{views:?}");
        for view in views.into_iter().filter(|v| *v != "explorer") {
            // TelemetryConsent.vue (sidebarModule) reports the sidebar's
            // "search" as findInFiles: "search" is the search tab's kind.
            let module = if view == "search" {
                "findInFiles"
            } else {
                view
            };
            assert!(
                MODULES.contains(&module),
                "side panel `{view}` isn't in MODULES"
            );
        }
    }

    /// The dialogs the UI counts (`DialogModule`, such as the Docker offer)
    /// and the features it reports (`Feature`), both in telemetry.ts.
    #[test]
    fn every_dialog_and_feature_the_ui_names_is_listed() {
        let ts = include_str!("../../../web/src/composables/telemetry.ts");
        let union = |name: &str| -> Vec<&str> {
            let decl = format!("export type {name} =");
            ts.lines()
                .find_map(|l| l.trim().strip_prefix(decl.as_str()))
                .unwrap_or_else(|| panic!("{name} in telemetry.ts"))
                .split('\'')
                .skip(1)
                .step_by(2)
                .collect()
        };
        let dialogs = union("DialogModule");
        assert!(dialogs.contains(&"dockerDetect"), "{dialogs:?}");
        for d in dialogs {
            assert!(MODULES.contains(&d), "dialog `{d}` isn't in MODULES");
        }
        let features = union("Feature");
        assert!(features.contains(&"docker_import"), "{features:?}");
        for f in features {
            assert!(FEATURES.contains(&f), "feature `{f}` isn't in FEATURES");
        }
    }

    #[test]
    fn each_new_day_counts_again() {
        let d1 = chrono::NaiveDate::from_ymd_opt(2026, 11, 17).unwrap();
        let d2 = d1.succ_opt().unwrap();
        let mut sent = SentToday::new();
        assert!(sent.first(d1, "app_started"), "the day's first launch");
        assert!(!sent.first(d1, "app_started"), "another window, same day");
        assert!(sent.first(d1, "feature_used:mcp_tool"), "keys are separate");
        assert!(!sent.first(d1, "feature_used:mcp_tool"));
        assert!(
            sent.first(d2, "app_started"),
            "left open overnight: the new day counts like a launch"
        );
        assert!(sent.first(d2, "feature_used:mcp_tool"));
        assert!(!sent.first(d2, "app_started"));
    }

    #[test]
    fn first_run_is_only_a_mark_on_the_first_launch() {
        let p = app_started_props(Some(true));
        assert_eq!(p.get("first_run"), Some(&Value::Bool(true)));
        assert_eq!(p.len(), 1, "nothing else rides along");
        assert!(app_started_props(Some(false)).is_empty());
        assert!(app_started_props(None).is_empty());
    }
}
