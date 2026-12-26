//! Updates. The check reads the updater manifest (`latest.json`, published
//! with each release, signed artifacts per platform) through
//! `tauri-plugin-updater`. When this install can update itself it works
//! like VS Code: the UI checks at launch and every few hours, downloads and
//! verifies the package in the background (`update_download`: minisign,
//! against the public key in `tauri.conf.json`), shows "Reiniciar para
//! actualizar" in the status bar (`update_install_and_restart`, after the
//! UI's quit guard), and a normal quit installs it without relaunching
//! (`install_on_quit`, from `quit_app` and `RunEvent::Exit`). With
//! `DBINE_AUTO_UPDATE=0` (managed machines) nothing is downloaded on its own
//! and the UI shows the notice instead. Otherwise (no manifest yet, a deb/rpm
//! install, the app run from the DMG, a build without the real key) it falls
//! back to GitHub's latest release and the UI offers the release page, which
//! `open_release_page` opens in the system browser. After an update,
//! `whats_new` gives the changelog sections since the previous version.
//! docs/updates.md.
//!
//! Only one window drives an update: the one whose check found it (the
//! owner). Progress events go to it alone; another window that checks while
//! a download runs is told which window has it. `update-state-changed` goes
//! to every window when a downloaded update becomes ready or goes away (the
//! status bar asks `update_state`).

use crate::error::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::Notify;

const LATEST_URL: &str = "https://api.github.com/repos/addlayer-io/dbine/releases/latest";
/// The changelog translations, read at the release's tag:
/// `{TRANSLATION_PREFIX}v<version>/changelog/CHANGELOG.<lang>.md`.
const TRANSLATION_PREFIX: &str = "https://raw.githubusercontent.com/addlayer-io/dbine/";
/// The UI languages with a changelog translation (English is the source,
/// and it's what latest.json and the GitHub release carry). The same list as
/// scripts/i18n/languages.json (check.py verifies it). A language added
/// later has only the versions since it shipped: the older ones come in
/// English (`localized_notes`).
const TRANSLATED: [&str; 12] = [
    "es", "pt", "fr", "it", "de", "ru", "zh", "ja", "ko", "uk", "pl", "id",
];
/// How long the translation may take before the English notes are used.
const TRANSLATION_TIMEOUT: Duration = Duration::from_secs(5);
/// Versions shown at most, like the English notes (changelog.py recent --count 5).
const RECENT_MAX: usize = 5;
/// The only pages `open_release_page` opens.
const RELEASES_PREFIX: &str = "https://github.com/addlayer-io/dbine/releases/";
/// Release notes past this many characters are cut (the dialog shows a summary).
const NOTES_MAX: usize = 8000;
/// The `pubkey` a build carries until the real one is set: it can't verify
/// anything, so such a build never tries to install.
const PUBKEY_PLACEHOLDER: &str = "DBINE_UPDATER_PUBKEY_PLACEHOLDER";
/// How often the download's progress reaches the UI, at most.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// Periodic checks closer than this to the last background check (from any
/// window) answer from memory: every window runs the timer (UI: every 6
/// hours), and only one of them reaches the network per period.
const PERIODIC_MIN_GAP: Duration = Duration::from_secs(5 * 60 * 60 + 50 * 60);
/// The environment variable that turns the automatic download and the
/// install on quit off (managed machines): `0`, `false`, `off` or `no`.
const AUTO_UPDATE_ENV: &str = "DBINE_AUTO_UPDATE";
/// Where the check goes, with the installation's id before `latest.json` (the
/// plugin fills in the platform, the architecture and the running version).
/// The address in `tauri.conf.json` is the same without the id.
const ENDPOINT_WITH_ID: &str =
    "https://update.dbine.com/{{target}}/{{arch}}/{{current_version}}/{id}/latest.json?v={v}&l={l}";
/// The setting that turns the installation id off (`false`); on by default.
const INSTALL_ID_SETTING: &str = "updates.sendInstallId";
/// This machine's id: random, made once, kept only here (the `local.` prefix
/// keeps it out of the cloud backup, so a copied configuration is another machine).
const INSTALL_ID_KEY: &str = "local.install_id";

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CheckForUpdateArgs {
    /// Asked by the user (Ayuda › Buscar actualizaciones…), not the startup check.
    #[serde(default)]
    pub manual: bool,
    /// The UI's periodic check (not the launch one): throttled across
    /// windows, see `PERIODIC_MIN_GAP`.
    #[serde(default)]
    pub periodic: bool,
    /// The UI language (`es`, `en`…): outside English, the notes come from
    /// that language's changelog when it can be read.
    #[serde(default)]
    pub lang: Option<String>,
}

/// What `check_for_update` answers.
#[derive(Serialize, Debug, PartialEq)]
pub struct UpdateInfo {
    /// The running app's version.
    pub current: String,
    /// The latest release's version (the tag without its leading `v`).
    pub latest: String,
    /// `latest` is newer than `current`.
    pub available: bool,
    /// The release page.
    pub url: String,
    /// The release notes (Markdown as written, cut to a sane length).
    pub notes: String,
    pub published_at: Option<String>,
    /// This install can download and install `latest` by itself.
    pub installable: bool,
    /// `installable` and automatic updates are on (`DBINE_AUTO_UPDATE` isn't
    /// set to turn them off): the UI downloads in the background and a quit
    /// installs, instead of showing the notice.
    pub auto: bool,
    /// Why it can't (`installable` false): `unsigned` (a build without the
    /// updater key), `location` (macOS: not run from an installed .app),
    /// `package` (a deb/rpm or MSI install), `portable_location` (the
    /// portable Windows exe in a folder it can't write to, or whose swap to
    /// this version already failed), `no_manifest` (the release has
    /// no updater manifest for this platform, or it couldn't be read),
    /// `flatpak` (the Flathub build: Flatpak updates it; nothing is checked).
    pub reason: Option<String>,
    /// `idle`, `downloading` or `ready` (downloaded and verified, waiting
    /// for the restart).
    pub phase: String,
    /// The window driving the update (its label), when one is.
    pub owner: Option<String>,
}

/// The fields used from GitHub's release object.
#[derive(Deserialize, Debug, Clone)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    Downloading,
    Ready,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Idle => "idle",
            Phase::Downloading => "downloading",
            Phase::Ready => "ready",
        }
    }
}

/// The update found by the last check, for the rest of this run.
struct Pending {
    owner: Option<String>,
    update: Option<Update>,
    /// The verified package, between the download and the restart.
    bytes: Option<Vec<u8>>,
    phase: Phase,
    cancel: Option<Arc<Notify>>,
}

static PENDING: Mutex<Pending> = Mutex::new(Pending {
    owner: None,
    update: None,
    bytes: None,
    phase: Phase::Idle,
    cancel: None,
});

fn pending() -> std::sync::MutexGuard<'static, Pending> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// The owner, if its window is still open.
fn live_owner(app: &AppHandle, p: &Pending) -> Option<String> {
    p.owner
        .clone()
        .filter(|l| app.get_webview_window(l).is_some())
}

/// When the last background check (launch or periodic, any window) went out.
static LAST_BACKGROUND: Mutex<Option<Instant>> = Mutex::new(None);

#[tauri::command(rename_all = "camelCase")]
pub async fn check_for_update(
    window: WebviewWindow,
    args: CheckForUpdateArgs,
) -> CommandResult<UpdateInfo> {
    let mut info = check(window, args.manual, args.periodic, args.lang.as_deref()).await?;
    // The notes are read only where they're shown: not for an update that
    // downloads silently in the background.
    let shown = args.manual || !info.auto;
    if info.available && shown {
        if let Some(lang) = translated_lang(args.lang.as_deref()) {
            if let Some(notes) =
                translated_notes(lang, &info.latest, &info.current, &info.notes).await
            {
                info.notes = truncate(&notes, NOTES_MAX);
            }
        }
    }
    Ok(info)
}

/// A periodic check this close to the last background one is answered from
/// memory. Records `now` when it isn't.
fn throttled(last: &mut Option<Instant>, now: Instant, periodic: bool) -> bool {
    if periodic && last.is_some_and(|t| now.saturating_duration_since(t) < PERIODIC_MIN_GAP) {
        return true;
    }
    *last = Some(now);
    false
}

/// What a check does with the update it found, given the one already
/// pending (its version and phase).
#[derive(Debug, PartialEq, Eq)]
enum OnFound {
    /// Take the found one: nothing pending, the pending one only offered,
    /// or a newer version than the one downloaded (it's replaced).
    Adopt,
    /// Keep the pending one: it's downloading, or it's the same version.
    Keep,
}

fn on_found(pending: Option<(&str, Phase)>, found: &str) -> OnFound {
    match pending {
        None | Some((_, Phase::Idle)) => OnFound::Adopt,
        Some((_, Phase::Downloading)) => OnFound::Keep,
        Some((v, Phase::Ready)) => {
            if compare_versions(found, v) == Some(Ordering::Greater) {
                OnFound::Adopt
            } else {
                OnFound::Keep
            }
        }
    }
}

fn up_to_date(current: String) -> UpdateInfo {
    UpdateInfo {
        latest: current.clone(),
        current,
        available: false,
        url: format!("{RELEASES_PREFIX}latest"),
        notes: String::new(),
        published_at: None,
        installable: false,
        auto: false,
        reason: None,
        phase: Phase::Idle.as_str().into(),
        owner: None,
    }
}

/// The downloaded update, if there is one, else `fallback`.
fn ready_or(
    app: &AppHandle,
    current: &str,
    fallback: impl FnOnce() -> CommandResult<UpdateInfo>,
) -> CommandResult<UpdateInfo> {
    let p = pending();
    match (p.phase, p.update.clone()) {
        (Phase::Ready, Some(u)) => Ok(offer_info(current, &u, p.phase, live_owner(app, &p))),
        _ => fallback(),
    }
}

async fn check(
    window: WebviewWindow,
    manual: bool,
    periodic: bool,
    lang: Option<&str>,
) -> CommandResult<UpdateInfo> {
    let app = window.app_handle().clone();
    let me = window.label().to_string();
    let current = app.package_info().version.to_string();
    // Flatpak updates the app (and Flathub's build has no updater key): no
    // check, nothing offered; the UI says where updates come from.
    if cfg!(feature = "flatpak") {
        return Ok(managed_info(current));
    }

    {
        let mut p = pending();
        // A download running, or one done and the user asking: answer with
        // it instead of checking again.
        if p.phase == Phase::Downloading || (manual && p.phase == Phase::Ready) {
            if let Some(u) = p.update.clone() {
                let owner = live_owner(&app, &p);
                // Downloaded: any window can restart (the bytes are here).
                // Downloading: the owner keeps it while its window is open.
                let take = p.phase == Phase::Ready || owner.is_none();
                if take && owner.as_deref() != Some(me.as_str()) {
                    set_owner(&app, &mut p, &me);
                }
                let owner = if take { Some(me.clone()) } else { owner };
                return Ok(offer_info(&current, &u, p.phase, owner));
            }
        }
    }
    if !manual {
        let skip = throttled(
            &mut LAST_BACKGROUND.lock().unwrap_or_else(|e| e.into_inner()),
            Instant::now(),
            periodic,
        );
        if skip {
            return ready_or(&app, &current, || Ok(up_to_date(current.clone())));
        }
    }
    tracing::info!(manual, periodic, window = %me, "checking for updates");

    if let Some(reason) = self_update_block(&app) {
        return github_check(&current, reason).await;
    }
    let updater = match build_updater(&app, lang) {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("updater unavailable: {e}");
            return github_check(&current, "no_manifest").await;
        }
    };
    let checked = updater.check().await;
    match checked {
        // The portable exe couldn't swap in this version before: the notice,
        // instead of downloading it again on every run.
        Ok(Some(u)) if failed_swap(&app, &u.version) => {
            tracing::info!(version = %u.version, "swapping in this version failed before: offering its page");
            github_check(&current, "portable_location").await
        }
        Ok(Some(u)) => {
            let mut p = pending();
            let held = p.update.as_ref().map(|h| (h.version.clone(), p.phase));
            match (
                on_found(held.as_ref().map(|(v, ph)| (v.as_str(), *ph)), &u.version),
                p.update.clone(),
            ) {
                // A check from another window may have started a download
                // meanwhile, or this version is already downloaded.
                (OnFound::Keep, Some(running)) => Ok(offer_info(
                    &current,
                    &running,
                    p.phase,
                    live_owner(&app, &p),
                )),
                _ => {
                    let replaced = p.phase == Phase::Ready;
                    if let (true, Some((old, _))) = (replaced, held.as_ref()) {
                        tracing::info!(%old, new = %u.version, "a newer version replaces the downloaded update");
                    }
                    p.update = Some(u.clone());
                    p.bytes = None;
                    p.phase = Phase::Idle;
                    set_owner(&app, &mut p, &me);
                    drop(p);
                    if replaced {
                        let _ = app.emit("update-state-changed", ());
                    }
                    Ok(offer_info(&current, &u, Phase::Idle, Some(me)))
                }
            }
        }
        // Nothing newer than this version; a downloaded update stays.
        Ok(None) => ready_or(&app, &current, || Ok(up_to_date(current.clone()))),
        // No manifest (releases up to 0.1.3, or the moment between creating
        // a release and uploading it), this platform missing from it, the
        // network, a bad JSON: the release page still works. A downloaded
        // update (verified earlier) is still the answer.
        Err(e) => {
            if matches!(e, tauri_plugin_updater::Error::ReleaseNotFound) {
                // The plugin's own log is filtered out (lib.rs): it calls this an error.
                tracing::info!(
                    "no latest.json in the latest release (or HTTP error), asking GitHub"
                );
            } else {
                tracing::warn!("updater manifest unavailable, asking GitHub: {e}");
            }
            if let Ok(ready) = ready_or(&app, &current, || Err(CommandError::Cancelled)) {
                return Ok(ready);
            }
            github_check(&current, "no_manifest").await
        }
    }
}

/// What a check answers when the system's package manager (Flatpak) updates
/// the app: nothing available, reason `flatpak`.
fn managed_info(current: String) -> UpdateInfo {
    UpdateInfo {
        latest: current.clone(),
        current,
        available: false,
        url: format!("{RELEASES_PREFIX}latest"),
        notes: String::new(),
        published_at: None,
        installable: false,
        auto: false,
        reason: Some("flatpak".into()),
        phase: Phase::Idle.as_str().into(),
        owner: None,
    }
}

/// `owner` becomes `me`; the previous owner's dialog closes.
fn set_owner(app: &AppHandle, p: &mut Pending, me: &str) {
    if let Some(old) = p.owner.replace(me.to_string()) {
        if old != me {
            let _ = app.emit_to(old.as_str(), "update-owner-changed", me);
        }
    }
}

fn offer_info(current: &str, u: &Update, phase: Phase, owner: Option<String>) -> UpdateInfo {
    UpdateInfo {
        current: current.to_string(),
        latest: u.version.clone(),
        available: true,
        url: tag_url(&u.version),
        notes: truncate(
            &notes_since(u.body.as_deref().unwrap_or(""), current),
            NOTES_MAX,
        ),
        published_at: u
            .raw_json
            .get("pub_date")
            .and_then(|d| d.as_str())
            .map(str::to_string),
        installable: true,
        auto: auto_update_enabled(),
        reason: None,
        phase: phase.as_str().into(),
        owner,
    }
}

fn tag_url(version: &str) -> String {
    format!("{RELEASES_PREFIX}tag/v{version}")
}

/// The pre-updater check: GitHub's latest release, offered as a page.
async fn github_check(current: &str, reason: &str) -> CommandResult<UpdateInfo> {
    let release = fetch_latest().await?;
    let mut info = evaluate(current, release)?;
    info.reason = Some(reason.to_string());
    Ok(info)
}

/// Turned off by the setting or by `DO_NOT_TRACK` (any value but empty or
/// `0`/`false`) or `DBINE_TELEMETRY=0|false|off|no`.
fn install_id_off(
    setting: Option<&serde_json::Value>,
    do_not_track: Option<&str>,
    telemetry: Option<&str>,
) -> bool {
    let lower = |v: Option<&str>| v.map(|v| v.trim().to_ascii_lowercase());
    setting == Some(&serde_json::Value::Bool(false))
        || lower(do_not_track).is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
        || lower(telemetry).is_some_and(|v| matches!(v.as_str(), "0" | "false" | "off" | "no"))
}

/// The operating system's version as the update service takes it (letters,
/// digits, dots, dashes and underscores; a space becomes a dash).
fn clean_os_version(v: &str) -> String {
    v.chars()
        .map(|c| if c == ' ' { '-' } else { c })
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .take(32)
        .collect()
}

/// The UI language (`es`, `pt-BR`) as the update service takes it, or empty.
fn clean_lang(lang: Option<&str>) -> String {
    let lang = lang.unwrap_or_default();
    let mut parts = lang.splitn(2, '-');
    let a = parts.next().unwrap_or_default();
    let ok = a.len() == 2
        && a.bytes().all(|b| b.is_ascii_lowercase())
        && parts.next().is_none_or(|b| {
            (2..=4).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_alphabetic())
        });
    if ok {
        lang.to_string()
    } else {
        String::new()
    }
}

/// The address of the update check for this machine: its id in the path, and
/// the system version and UI language in the query (not headers: a redirect
/// would carry those to GitHub, and the service's redirect has no query).
fn endpoint_with_id(id: &str, os_version: &str, lang: Option<&str>) -> String {
    ENDPOINT_WITH_ID
        .replace("{id}", id)
        .replace("{v}", &clean_os_version(os_version))
        .replace("{l}", &clean_lang(lang))
}

/// A new random id: 32 lowercase hex.
fn new_install_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn valid_install_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// This machine's id for the update check, made on first use; `None` when it's
/// turned off (the check then counts by address, approximately).
fn install_id(app: &AppHandle) -> Option<String> {
    let state = app.try_state::<crate::state::AppState>()?;
    let setting = state.store.get_setting(INSTALL_ID_SETTING).ok().flatten();
    let env = |k: &str| std::env::var(k).ok();
    if install_id_off(
        setting.as_ref(),
        env("DO_NOT_TRACK").as_deref(),
        env("DBINE_TELEMETRY").as_deref(),
    ) {
        return None;
    }
    if let Ok(Some(serde_json::Value::String(id))) = state.store.get_setting(INSTALL_ID_KEY) {
        if valid_install_id(&id) {
            return Some(id);
        }
    }
    let id = new_install_id();
    state
        .store
        .set_setting(INSTALL_ID_KEY, Some(&serde_json::Value::String(id.clone())))
        .ok()?;
    Some(id)
}

fn build_updater(
    app: &AppHandle,
    lang: Option<&str>,
) -> Result<tauri_plugin_updater::Updater, tauri_plugin_updater::Error> {
    let cleanup = app.clone();
    #[allow(unused_mut)]
    let mut builder = app
        .updater_builder()
        .timeout(Duration::from_secs(10))
        // Windows only: the plugin starts the installer and ends the process
        // itself, so `RunEvent::Exit` never comes. This replaces the
        // plugin's own hook (`cleanup_before_exit`), so it's called here too.
        .on_before_exit(move || {
            crate::prepare_exit(&cleanup);
            crate::exit_cleanup(&cleanup);
            cleanup.cleanup_before_exit();
        });
    if let Some(target) = updater_target(portable_exe(app)) {
        builder = builder.target(target);
    }
    // The installation's id goes in the path to AddLayer's update service, which
    // counts machines with it; the redirect to GitHub doesn't carry it.
    if let Some(id) = install_id(app) {
        let url = endpoint_with_id(&id, crate::commands::feedback::os().1, lang);
        let url = url.parse().map_err(tauri_plugin_updater::Error::UrlParse)?;
        builder = builder.endpoints(vec![url])?;
    }
    // Tests only: a local manifest and a test key (docs/updates.md).
    #[cfg(debug_assertions)]
    {
        if let Some(url) = debug_env("DBINE_UPDATE_ENDPOINT") {
            let url = url.parse().map_err(tauri_plugin_updater::Error::UrlParse)?;
            builder = builder.endpoints(vec![url])?;
        }
        if let Some(key) = debug_env("DBINE_UPDATE_PUBKEY") {
            builder = builder.pubkey(key);
        }
    }
    builder.build()
}

#[cfg(debug_assertions)]
fn debug_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// The updater public key this build verifies with.
fn configured_pubkey(app: &AppHandle) -> String {
    #[cfg(debug_assertions)]
    if let Some(key) = debug_env("DBINE_UPDATE_PUBKEY") {
        return key;
    }
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|u| u.get("pubkey"))
        .and_then(|k| k.as_str())
        .unwrap_or("")
        .to_string()
}

fn is_placeholder_pubkey(key: &str) -> bool {
    let key = key.trim();
    key.is_empty() || key == PUBKEY_PLACEHOLDER
}

/// Why this install can't update itself, if it can't.
fn self_update_block(app: &AppHandle) -> Option<&'static str> {
    if is_placeholder_pubkey(&configured_pubkey(app)) {
        return Some("unsigned");
    }
    platform_block(app)
}

#[cfg(target_os = "macos")]
fn platform_block(_app: &AppHandle) -> Option<&'static str> {
    let exe = std::env::current_exe().ok()?;
    (!mac_location_ok(&exe.to_string_lossy())).then_some("location")
}

#[cfg(windows)]
fn platform_block(app: &AppHandle) -> Option<&'static str> {
    let portable = portable_exe(app);
    let writable = portable
        && std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(crate::portable::folder_writable))
            .unwrap_or(false);
    windows_block(portable, writable, tauri::utils::platform::bundle_type())
}

/// Windows: why this install can't update itself. The portable exe swaps
/// its own file (portable.rs), so its folder must be writable; an NSIS
/// install runs the new setup; the MSI (or an unknown package) would need
/// another manifest entry.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_block(
    portable: bool,
    writable: bool,
    bundle: Option<tauri::utils::config::BundleType>,
) -> Option<&'static str> {
    if portable {
        return (!writable).then_some("portable_location");
    }
    (bundle != Some(tauri::utils::config::BundleType::Nsis)).then_some("package")
}

/// The manifest entry this install asks for: the portable exe has its own,
/// `windows-x86_64-portable-zst` (the signed exe compressed with zstd, with
/// the signature of those compressed bytes; portable.rs inflates it); every
/// other install takes the plugin's default, the entry of its own
/// installer. `windows-x86_64-portable`, the raw exe, stays in latest.json
/// for portable copies that ask for it.
fn updater_target(portable: bool) -> Option<&'static str> {
    portable.then_some("windows-x86_64-portable-zst")
}

/// This process is the portable Windows exe (portable.rs).
fn portable_exe(app: &AppHandle) -> bool {
    crate::portable::is_portable(&app.config().identifier)
}

/// The portable exe already failed to swap in `version` (portable.rs).
fn failed_swap(app: &AppHandle, version: &str) -> bool {
    portable_exe(app)
        && app
            .path()
            .app_local_data_dir()
            .is_ok_and(|dir| crate::portable::swap_failed_for(&dir, version))
}

/// Puts the downloaded, verified package in place. The portable exe
/// inflates its payload into a new exe and swaps its own file, and never
/// runs an installer, which would leave an installed copy behind; when the
/// swap fails, later runs show the notice for this version instead of
/// downloading it again. Every other install hands the package to the
/// plugin.
fn install_package(app: &AppHandle, update: &Update, bytes: &[u8]) -> Result<(), String> {
    if portable_exe(app) {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        return crate::portable::replace_self(&exe, bytes).map_err(|e| {
            if let Ok(dir) = app.path().app_local_data_dir() {
                crate::portable::record_failed_swap(&dir, &update.version);
            }
            e.to_string()
        });
    }
    update.install(bytes).map_err(|e| chain(&e))
}

#[cfg(target_os = "linux")]
fn platform_block(app: &AppHandle) -> Option<&'static str> {
    use tauri::utils::{config::BundleType, platform::bundle_type};
    // deb/rpm: the system's package manager owns the files. Both checks: a
    // deb/rpm install started from an AppImage's process inherits `APPIMAGE`.
    (app.env().appimage.is_none() || bundle_type() != Some(BundleType::AppImage))
        .then_some("package")
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn platform_block(_app: &AppHandle) -> Option<&'static str> {
    Some("package")
}

/// macOS: the executable is inside an installed `.app` the updater can
/// replace. Not from `cargo tauri dev`, the mounted DMG or a translocated
/// copy (an app opened from Downloads without moving it).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn mac_location_ok(exe: &str) -> bool {
    exe.contains(".app/Contents/MacOS/")
        && !exe.contains("/AppTranslocation/")
        && !exe.starts_with("/Volumes/")
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateDownloadArgs {}

#[derive(Serialize, Clone)]
struct Progress {
    /// `downloading` or `verifying`.
    phase: &'static str,
    downloaded: u64,
    total: Option<u64>,
}

/// Downloads and verifies the update the last check found. Progress goes to
/// the owner window as `update-progress`; the bytes stay here for
/// `update_install_and_restart`.
#[tauri::command(rename_all = "camelCase")]
pub async fn update_download(window: WebviewWindow, args: UpdateDownloadArgs) -> CommandResult<()> {
    let _ = args;
    let app = window.app_handle().clone();
    let (update, cancel) = {
        let mut p = pending();
        match p.phase {
            Phase::Ready => return Ok(()),
            Phase::Downloading => {
                return Err(CommandError::BadRequest(
                    "la actualización ya se está descargando".into(),
                ))
            }
            Phase::Idle => {}
        }
        let Some(update) = p.update.clone() else {
            return Err(CommandError::BadRequest(
                "no hay ninguna actualización para descargar".into(),
            ));
        };
        let cancel = Arc::new(Notify::new());
        p.phase = Phase::Downloading;
        p.cancel = Some(cancel.clone());
        set_owner(&app, &mut p, window.label());
        (update, cancel)
    };

    let emit = |app: &AppHandle, progress: Progress| {
        if let Some(owner) = live_owner(app, &pending()) {
            let _ = app.emit_to(owner.as_str(), "update-progress", progress);
        }
    };
    let mut downloaded = 0u64;
    let mut last: Option<Instant> = None;
    let result = tokio::select! {
        r = update.download(
            |chunk, total| {
                downloaded += chunk as u64;
                if last.is_none_or(|t| t.elapsed() >= PROGRESS_EVERY) || Some(downloaded) == total {
                    last = Some(Instant::now());
                    emit(&app, Progress { phase: "downloading", downloaded, total });
                }
            },
            || emit(&app, Progress { phase: "verifying", downloaded: 0, total: None }),
        ) => Some(r),
        _ = cancel.notified() => None,
    };

    let mut p = pending();
    p.cancel = None;
    let outcome = match result {
        Some(Ok(bytes)) => {
            tracing::info!(version = %update.version, size = bytes.len(), "update downloaded and verified");
            p.bytes = Some(bytes);
            p.phase = Phase::Ready;
            Ok(())
        }
        Some(Err(e)) => {
            p.phase = Phase::Idle;
            tracing::warn!("update download failed: {e}");
            Err(download_error(&e))
        }
        None => {
            p.phase = Phase::Idle;
            tracing::info!("update download cancelled");
            Err(CommandError::Cancelled)
        }
    };
    // The owner may not be the window awaiting this command (it was closed
    // and another one took the download over): tell it how it ended.
    if let Some(owner) = live_owner(&app, &p) {
        let _ = app.emit_to(owner.as_str(), "update-finished", Finished::of(&outcome));
    }
    drop(p);
    // Every window's status bar: "Reiniciar para actualizar".
    if outcome.is_ok() {
        let _ = app.emit("update-state-changed", ());
    }
    outcome
}

/// `update-finished`: how a download ended (to the owner window).
#[derive(Serialize, Clone)]
struct Finished {
    ok: bool,
    cancelled: bool,
    /// The error, as the command would return it (`{kind, message}`).
    error: Option<serde_json::Value>,
}

impl Finished {
    fn of(outcome: &CommandResult<()>) -> Self {
        match outcome {
            Ok(()) => Finished {
                ok: true,
                cancelled: false,
                error: None,
            },
            Err(CommandError::Cancelled) => Finished {
                ok: false,
                cancelled: true,
                error: None,
            },
            Err(e) => Finished {
                ok: false,
                cancelled: false,
                error: serde_json::to_value(e).ok(),
            },
        }
    }
}

fn download_error(e: &tauri_plugin_updater::Error) -> CommandError {
    use tauri_plugin_updater::Error as E;
    match e {
        E::Minisign(_)
        | E::Base64(_)
        | E::SignatureUtf8(_)
        | E::SignedVersionMismatch { .. }
        | E::MissingSignedVersion => {
            CommandError::Internal("la firma de la actualización no es válida".into())
        }
        other => CommandError::Connect(format!(
            "no se pudo descargar la actualización: {}",
            chain(other)
        )),
    }
}

/// Stops a running download.
#[tauri::command(rename_all = "camelCase")]
pub fn update_cancel() {
    if let Some(c) = pending().cancel.as_ref() {
        c.notify_one();
    }
}

/// Installs the downloaded update and relaunches DBine. Called by the UI's
/// quit guard once running tasks were dealt with (quitGuard.ts). Windows:
/// the plugin starts the installer (passive, relaunching the app) and ends
/// the process. The portable Windows exe swaps its own file and restarts
/// like the others: Tauri relaunches the path it started from, now the new
/// exe. macOS: it replaces the .app, asking for an administrator's
/// password when it can't write there. Linux: it rewrites the AppImage.
#[tauri::command(rename_all = "camelCase")]
pub async fn update_install_and_restart(app: AppHandle) -> CommandResult<()> {
    let (update, bytes) = {
        let mut p = pending();
        match (p.phase, p.update.clone(), p.bytes.take()) {
            (Phase::Ready, Some(u), Some(b)) => (u, b),
            (_, _, bytes) => {
                p.bytes = bytes;
                return Err(CommandError::BadRequest(
                    "la actualización todavía no se descargó".into(),
                ));
            }
        }
    };
    crate::prepare_exit(&app);
    // Off the async workers: macOS's admin prompt runs on the main thread
    // and this waits for it.
    let handle = app.clone();
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let r = install_package(&handle, &update, &bytes);
        (r, bytes)
    })
    .await;
    let err = match joined {
        Ok((Ok(()), _)) => {
            tracing::info!("update installed, restarting");
            app.request_restart();
            return Ok(());
        }
        Ok((Err(e), bytes)) => {
            pending().bytes = Some(bytes);
            e
        }
        Err(e) => {
            pending().phase = Phase::Idle;
            e.to_string()
        }
    };
    crate::cancel_exit();
    tracing::warn!("installing the update failed: {err}");
    Err(CommandError::Internal(format!(
        "no se pudo instalar la actualización: {err}"
    )))
}

/// Automatic updates (background download, install on quit) are on unless
/// `DBINE_AUTO_UPDATE` turns them off: `0`, `false`, `off` or `no`, in any
/// case. Anything else, or the variable missing, leaves them on.
fn auto_update_from(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no"
        )
    })
}

fn auto_update_enabled() -> bool {
    auto_update_from(std::env::var(AUTO_UPDATE_ENV).ok().as_deref())
}

/// Whether a quit installs the pending update: automatic updates on, not the
/// Flathub build, and a verified package in memory (`Ready` with its bytes;
/// `update_install_and_restart` takes them, so a restart doesn't install twice).
fn installs_on_quit(auto: bool, flatpak: bool, phase: Phase, has_bytes: bool) -> bool {
    auto && !flatpak && phase == Phase::Ready && has_bytes
}

/// macOS: the update can replace the .app without an administrator's
/// password. The plugin swaps the bundle with a rename in its folder, so the
/// folder must be writable, and the bundle must be this user's. Otherwise
/// the plugin would ask for a password, and a quit must not wait on a
/// prompt: the update stays for "Reiniciar para actualizar" or the next run.
#[cfg(target_os = "macos")]
fn mac_installs_without_prompt() -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    // …/DBine.app/Contents/MacOS/dbine
    let Some(bundle) = exe.ancestors().nth(3) else {
        return false;
    };
    let Some(folder) = bundle.parent() else {
        return false;
    };
    let probe = folder.join(format!(".dbine-update-probe-{}", std::process::id()));
    let writable = std::fs::create_dir(&probe).is_ok();
    if writable {
        let _ = std::fs::remove_dir(&probe);
    }
    let own = match (std::fs::metadata(bundle), std::env::home_dir()) {
        (Ok(b), Some(home)) => std::fs::metadata(home).is_ok_and(|h| h.uid() == b.uid()),
        _ => false,
    };
    writable && own
}

/// Installs the downloaded update as part of quitting, without relaunching:
/// the next launch is the new version. Called after the UI's quit guard
/// (`quit_app`) and on `RunEvent::Exit` (an OS quit that didn't need the
/// UI); the first call takes the package, so later ones do nothing. A
/// failure is logged and the quit goes on: the next run checks and
/// downloads again.
///
/// - Windows: the plugin runs `on_before_exit` (the exit cleanup), starts
///   the NSIS installer in passive mode without `/R` and ends the process;
///   the installer closes what's left of DBine itself. The portable exe
///   swaps its own file and the quit goes on.
/// - macOS: the plugin swaps the .app in place (a single rename on APFS).
///   Skipped when that would need an administrator's password.
/// - Linux (AppImage): the plugin rewrites the AppImage file.
pub(crate) fn install_on_quit(app: &AppHandle) {
    let (update, bytes) = {
        let mut p = pending();
        if !installs_on_quit(
            auto_update_enabled(),
            cfg!(feature = "flatpak"),
            p.phase,
            p.bytes.is_some(),
        ) {
            return;
        }
        let (Some(update), Some(bytes)) = (p.update.clone(), p.bytes.take()) else {
            return;
        };
        p.phase = Phase::Idle;
        (update, bytes)
    };
    #[cfg(target_os = "macos")]
    if !mac_installs_without_prompt() {
        tracing::info!(version = %update.version, "the update needs an administrator to install: left for the next run");
        return;
    }
    // Nothing on screen looks frozen while it installs.
    for w in app.webview_windows().values() {
        let _ = w.hide();
    }
    tracing::info!(version = %update.version, "installing the update on quit");
    let started = Instant::now();
    // Windows: no relaunch after the installer (the user quit).
    let update = update.restart_after_install(false);
    match install_package(app, &update, &bytes) {
        Ok(()) => tracing::info!(
            version = %update.version,
            ms = started.elapsed().as_millis() as u64,
            "update installed on quit"
        ),
        Err(e) => tracing::warn!("installing the update on quit failed, quitting anyway: {e}"),
    }
}

/// The downloaded update waiting for a restart, if there is one (the status
/// bar's "Reiniciar para actualizar").
#[tauri::command(rename_all = "camelCase")]
pub fn update_state(app: AppHandle) -> Option<UpdateInfo> {
    let current = app.package_info().version.to_string();
    let p = pending();
    match (p.phase, p.update.as_ref()) {
        (Phase::Ready, Some(u)) if p.bytes.is_some() => {
            Some(offer_info(&current, u, p.phase, live_owner(&app, &p)))
        }
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WhatsNewArgs {
    /// The version that ran before this one.
    pub since: String,
    /// The UI language, as for `check_for_update`.
    #[serde(default)]
    pub lang: Option<String>,
}

/// What a first launch after an update shows.
#[derive(Serialize, Debug, PartialEq)]
pub struct WhatsNew {
    pub previous: String,
    pub current: String,
    /// The changelog sections after `previous` up to this version, newest
    /// first, under `## Version x.y.z` (at most `RECENT_MAX`).
    pub notes: String,
}

/// The changelog sections between the version that ran before (`since`) and
/// this one, from the changelog at this version's tag: the translation when
/// the UI language has one (the versions it lacks in English), else English.
/// `None` when this version isn't newer than `since` or the changelog has no
/// section for it (a dev build). An error when the English changelog can't
/// be read (offline): the UI asks again on the next launch.
#[tauri::command(rename_all = "camelCase")]
pub async fn whats_new(app: AppHandle, args: WhatsNewArgs) -> CommandResult<Option<WhatsNew>> {
    let current = app.package_info().version.to_string();
    if compare_versions(&current, &args.since) != Some(Ordering::Greater) {
        return Ok(None);
    }
    let english = fetch_changelog(&current, "CHANGELOG.md").await?;
    let Some(english) = localized_notes(&english, &current, &args.since, "") else {
        return Ok(None);
    };
    let mut notes = english.clone();
    if let Some(lang) = translated_lang(args.lang.as_deref()) {
        if let Some(tr) = translated_notes(lang, &current, &args.since, &english).await {
            notes = tr;
        }
    }
    Ok(Some(WhatsNew {
        previous: args.since,
        current,
        notes: truncate(&notes, NOTES_MAX),
    }))
}

/// `path` in the repository at `v<version>` (raw.githubusercontent).
async fn fetch_changelog(version: &str, path: &str) -> CommandResult<String> {
    if parse_version(version).is_none()
        || !version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        return Err(CommandError::BadRequest(format!(
            "versión inválida: {version}"
        )));
    }
    let url = format!("{TRANSLATION_PREFIX}v{version}/{path}");
    let fetched = async {
        let resp = client()
            .get(&url)
            .timeout(TRANSLATION_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        resp.text().await
    };
    fetched.await.map_err(|e| {
        CommandError::Connect(format!(
            "no se pudo leer el registro de cambios: {}",
            chain(&e)
        ))
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenReleasePageArgs {
    pub url: String,
}

/// Open a release page in the browser. Only this project's release pages:
/// the web side can't open arbitrary links through this.
#[tauri::command(rename_all = "camelCase")]
pub async fn open_release_page(
    app: tauri::AppHandle,
    args: OpenReleasePageArgs,
) -> CommandResult<()> {
    use tauri_plugin_opener::OpenerExt;
    if !args.url.starts_with(RELEASES_PREFIX) {
        return Err(CommandError::BadRequest(
            "dirección de descarga inválida".into(),
        ));
    }
    app.opener()
        .open_url(&args.url, None::<&str>)
        .map_err(|e| CommandError::Internal(format!("no se pudo abrir el navegador: {e}")))
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(concat!("DBine/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_default()
    })
}

async fn fetch_latest() -> CommandResult<Release> {
    let resp = client()
        .get(LATEST_URL)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|e| {
            CommandError::Connect(format!("no se pudo consultar GitHub: {}", chain(&e)))
        })?;
    let status = resp.status();
    if !status.is_success() {
        return Err(CommandError::Connect(format!("GitHub respondió {status}")));
    }
    let text = resp.text().await.map_err(|e| {
        CommandError::Connect(format!("no se pudo consultar GitHub: {}", chain(&e)))
    })?;
    parse_release(&text)
}

fn parse_release(json: &str) -> CommandResult<Release> {
    serde_json::from_str(json)
        .map_err(|e| CommandError::Internal(format!("respuesta de GitHub inválida: {e}")))
}

fn evaluate(current: &str, release: Release) -> CommandResult<UpdateInfo> {
    let latest = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let newer = compare_versions(&latest, current)
        .ok_or_else(|| CommandError::Internal(format!("versión inválida: {latest}")))?;
    Ok(UpdateInfo {
        current: current.to_string(),
        available: newer == Ordering::Greater,
        latest,
        url: release.html_url,
        notes: truncate(
            &notes_since(release.body.as_deref().unwrap_or(""), current),
            NOTES_MAX,
        ),
        published_at: release.published_at,
        installable: false,
        auto: false,
        reason: None,
        phase: Phase::Idle.as_str().into(),
        owner: None,
    })
}

/// A parsed `major.minor.patch[-pre][+build]` (minor and patch may be missing).
struct Version<'a> {
    nums: [u64; 3],
    pre: Option<&'a str>,
}

fn parse_version(v: &str) -> Option<Version<'_>> {
    let v = v.trim();
    let v = v.split_once('+').map_or(v, |(core, _)| core);
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (v, None),
    };
    let mut nums = [0u64; 3];
    let mut parts = core.split('.');
    for (i, n) in nums.iter_mut().enumerate() {
        match parts.next() {
            Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
                *n = p.parse().ok()?
            }
            None if i > 0 => break,
            _ => return None,
        }
    }
    if parts.next().is_some() {
        return None;
    }
    Some(Version { nums, pre })
}

/// Semver order, numerically: `0.1.10 > 0.1.9`, and a release is newer
/// than its pre-releases (`1.0.0 > 1.0.0-beta.2`). `None` when either
/// isn't a version.
fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (a, b) = (parse_version(a)?, parse_version(b)?);
    Some(a.nums.cmp(&b.nums).then_with(|| match (a.pre, b.pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => compare_pre(x, y),
    }))
}

/// Pre-release identifiers, one by one: numbers numerically and below
/// words; more identifiers win when the shared ones are equal.
fn compare_pre(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.split('.'), b.split('.'));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                let o = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
        }
    }
}

/// The notes of the versions newer than `current`. A release carries the
/// changelog of its last few versions, each under `## Version x.y.z`
/// (scripts/changelog.py recent), so someone several versions behind reads
/// all they're getting. Notes without version headings come back whole.
fn notes_since(body: &str, current: &str) -> String {
    let mut out = String::new();
    let (mut found, mut keep) = (false, true);
    for line in body.lines() {
        if let Some(v) = heading_version(line) {
            found = true;
            keep = compare_versions(v, current) == Some(Ordering::Greater);
        }
        if keep {
            out.push_str(line);
            out.push('\n');
        }
    }
    if found {
        out.trim().to_string()
    } else {
        body.trim().to_string()
    }
}

/// The version a changelog heading names: `## Version x.y.z` (release
/// notes) or `## [x.y.z] - date` (CHANGELOG files; `[Unreleased]` comes back
/// as is and isn't a version).
fn heading_version(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix("## ")?;
    if let Some(v) = rest.strip_prefix("Version ") {
        return Some(v.trim());
    }
    Some(rest.strip_prefix('[')?.split_once(']')?.0.trim())
}

/// `lang` when the changelog has a translation to it (`pt-BR` counts as `pt`).
fn translated_lang(lang: Option<&str>) -> Option<&'static str> {
    let code = lang?.split(['-', '_']).next()?.to_ascii_lowercase();
    TRANSLATED.into_iter().find(|l| *l == code)
}

/// The notes in `lang`, from `changelog/CHANGELOG.<lang>.md` at `latest`'s
/// tag, with `english` (the English notes) for the versions the translation
/// doesn't have. `None` on any failure (offline, no such file, a file without
/// `latest`): the caller keeps the English notes.
async fn translated_notes(
    lang: &str,
    latest: &str,
    current: &str,
    english: &str,
) -> Option<String> {
    // A version, not a path: it goes into the URL.
    parse_version(latest)?;
    if !latest
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        return None;
    }
    let url = format!("{TRANSLATION_PREFIX}v{latest}/changelog/CHANGELOG.{lang}.md");
    let fetched = async {
        let resp = client()
            .get(&url)
            .timeout(TRANSLATION_TIMEOUT)
            .send()
            .await?
            .error_for_status()?;
        resp.text().await
    };
    match fetched.await {
        Ok(md) => {
            let notes = localized_notes(&md, latest, current, english);
            if notes.is_none() {
                tracing::info!(
                    lang,
                    latest,
                    "changelog translation without this version, using English notes"
                );
            }
            notes
        }
        Err(e) => {
            tracing::info!(
                lang,
                "changelog translation unavailable, using English notes: {}",
                chain(&e)
            );
            None
        }
    }
}

/// A changelog's sections by version, in file order.
fn version_sections(md: &str) -> Vec<(&str, String)> {
    let mut sections: Vec<(&str, String)> = Vec::new();
    for line in md.lines() {
        if let Some(v) = heading_version(line) {
            sections.push((v, String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    sections
}

/// From a translated CHANGELOG, the versions after `current` up to
/// `latest` (at most `RECENT_MAX`, newest first), each under
/// `## Version x.y.z` like the English notes. A version the translation
/// doesn't have (a language added after it shipped) comes from `english`,
/// the English notes. `None` when `latest` isn't in the translation.
fn localized_notes(md: &str, latest: &str, current: &str, english: &str) -> Option<String> {
    let translated = version_sections(md);
    if !translated
        .iter()
        .any(|(v, _)| compare_versions(v, latest) == Some(Ordering::Equal))
    {
        return None;
    }
    let wanted = |v: &str| {
        compare_versions(v, current) == Some(Ordering::Greater)
            && compare_versions(v, latest).is_some_and(|o| o != Ordering::Greater)
    };
    let fallback = version_sections(english);
    let mut versions: Vec<(&str, &str)> = Vec::new();
    for (v, body) in translated.iter().chain(fallback.iter()) {
        if body.trim().is_empty()
            || !wanted(v)
            || versions
                .iter()
                .any(|(k, _)| compare_versions(k, v) == Some(Ordering::Equal))
        {
            continue;
        }
        versions.push((v, body.trim()));
    }
    // Newest first, whichever file each one came from.
    versions.sort_by(|a, b| compare_versions(b.0, a.0).unwrap_or(Ordering::Equal));
    let kept: Vec<String> = versions
        .iter()
        .take(RECENT_MAX)
        .map(|(v, body)| format!("## Version {v}\n\n{body}"))
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("\n\n"))
    }
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", s[..i].trim_end()),
        None => s.to_string(),
    }
}

/// An error with its causes ("error sending request" alone hides why).
fn chain(e: &dyn std::error::Error) -> String {
    let mut why = e.to_string();
    let mut src = e.source();
    while let Some(s) = src {
        why.push_str(": ");
        why.push_str(&s.to_string());
        src = s.source();
    }
    why
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flatpak_build_offers_nothing() {
        let info = managed_info("0.1.11".into());
        assert!(!info.available && !info.installable);
        assert_eq!(
            (info.current.as_str(), info.latest.as_str()),
            ("0.1.11", "0.1.11")
        );
        assert_eq!(info.reason.as_deref(), Some("flatpak"));
        assert_eq!(info.phase, "idle");
    }

    #[test]
    fn a_newer_version_replaces_the_downloaded_one() {
        use Phase::*;
        assert_eq!(on_found(None, "1.4.0"), OnFound::Adopt);
        // Only offered (not downloaded): the latest found wins.
        assert_eq!(on_found(Some(("1.3.0", Idle)), "1.4.0"), OnFound::Adopt);
        // A download running isn't interrupted.
        assert_eq!(
            on_found(Some(("1.3.0", Downloading)), "1.4.0"),
            OnFound::Keep
        );
        // Downloaded: replaced only by a newer version.
        assert_eq!(on_found(Some(("1.3.0", Ready)), "1.4.0"), OnFound::Adopt);
        assert_eq!(on_found(Some(("1.3.0", Ready)), "1.3.10"), OnFound::Adopt);
        assert_eq!(on_found(Some(("1.3.0", Ready)), "1.3.0"), OnFound::Keep);
        assert_eq!(on_found(Some(("1.4.0", Ready)), "1.3.9"), OnFound::Keep);
        assert_eq!(on_found(Some(("1.4.0", Ready)), "garbage"), OnFound::Keep);
    }

    #[test]
    fn installs_on_quit_only_a_verified_package_with_auto_updates_on() {
        use Phase::*;
        assert!(installs_on_quit(true, false, Ready, true));
        // DBINE_AUTO_UPDATE=0, the Flathub build.
        assert!(!installs_on_quit(false, false, Ready, true));
        assert!(!installs_on_quit(true, true, Ready, true));
        // Not downloaded, still downloading, or taken by a restart.
        assert!(!installs_on_quit(true, false, Idle, false));
        assert!(!installs_on_quit(true, false, Downloading, false));
        assert!(!installs_on_quit(true, false, Ready, false));
    }

    #[test]
    fn the_env_var_turns_auto_updates_off() {
        assert!(auto_update_from(None));
        assert!(auto_update_from(Some("1")));
        assert!(auto_update_from(Some("true")));
        assert!(auto_update_from(Some("")));
        for off in ["0", "false", "FALSE", "off", "Off", "no", " 0 "] {
            assert!(!auto_update_from(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn periodic_checks_are_throttled_across_windows() {
        let t0 = Instant::now();
        let mut last = None;
        // The launch check always goes out, and starts the period.
        assert!(!throttled(&mut last, t0, false));
        assert!(throttled(&mut last, t0 + Duration::from_secs(60), true));
        assert!(throttled(
            &mut last,
            t0 + PERIODIC_MIN_GAP - Duration::from_secs(1),
            true
        ));
        let t1 = t0 + PERIODIC_MIN_GAP;
        assert!(!throttled(&mut last, t1, true));
        assert_eq!(last, Some(t1));
        // A second window's timer right after: answered from memory.
        assert!(throttled(&mut last, t1 + Duration::from_secs(5), true));
        // The first periodic check of a run, with no launch check before.
        let mut fresh = None;
        assert!(!throttled(&mut fresh, t0, true));
    }

    #[test]
    fn compares_versions_numerically() {
        use Ordering::*;
        assert_eq!(compare_versions("0.1.10", "0.1.9"), Some(Greater));
        assert_eq!(compare_versions("0.2.0", "0.1.99"), Some(Greater));
        assert_eq!(compare_versions("1.0.0", "0.99.99"), Some(Greater));
        assert_eq!(compare_versions("0.1.2", "0.1.2"), Some(Equal));
        assert_eq!(compare_versions("0.1.1", "0.1.2"), Some(Less));
        assert_eq!(compare_versions("1.2", "1.2.0"), Some(Equal));
        assert_eq!(compare_versions("1.0.0+build.5", "1.0.0"), Some(Equal));
        assert_eq!(compare_versions("1.0.0", "1.0.0-beta.2"), Some(Greater));
        assert_eq!(
            compare_versions("1.0.0-beta.10", "1.0.0-beta.2"),
            Some(Greater)
        );
        assert_eq!(
            compare_versions("1.0.0-beta", "1.0.0-alpha.1"),
            Some(Greater)
        );
        assert_eq!(compare_versions("1.0.0-alpha", "1.0.0-alpha.1"), Some(Less));
        assert_eq!(compare_versions("1.0.0-1", "1.0.0-alpha"), Some(Less));
        assert_eq!(compare_versions("abc", "1.0.0"), None);
        assert_eq!(compare_versions("1.0.0.0", "1.0.0"), None);
        assert_eq!(compare_versions("1..0", "1.0.0"), None);
        assert_eq!(compare_versions("", "1.0.0"), None);
    }

    const SAMPLE: &str = r###"{
        "url": "https://api.github.com/repos/addlayer-io/dbine/releases/1",
        "html_url": "https://github.com/addlayer-io/dbine/releases/tag/v0.1.2",
        "id": 1,
        "tag_name": "v0.1.2",
        "name": "DBine 0.1.2",
        "draft": false,
        "prerelease": false,
        "published_at": "2026-09-30T12:00:00Z",
        "assets": [],
        "body": "## Novedades\n\n- Ejecución de scripts"
    }"###;

    #[test]
    fn parses_a_release_and_compares() {
        let info = evaluate("0.1.1", parse_release(SAMPLE).unwrap()).unwrap();
        assert_eq!(
            info,
            UpdateInfo {
                current: "0.1.1".into(),
                latest: "0.1.2".into(),
                available: true,
                url: "https://github.com/addlayer-io/dbine/releases/tag/v0.1.2".into(),
                notes: "## Novedades\n\n- Ejecución de scripts".into(),
                published_at: Some("2026-09-30T12:00:00Z".into()),
                installable: false,
                auto: false,
                reason: None,
                phase: "idle".into(),
                owner: None,
            }
        );
        assert!(
            !evaluate("0.1.2", parse_release(SAMPLE).unwrap())
                .unwrap()
                .available
        );
        assert!(
            !evaluate("0.2.0", parse_release(SAMPLE).unwrap())
                .unwrap()
                .available
        );
    }

    #[test]
    fn tolerates_missing_notes_and_rejects_bad_payloads() {
        let r =
            parse_release(r#"{"tag_name":"0.3.0","html_url":"https://github.com/x","body":null}"#)
                .unwrap();
        let info = evaluate("0.2.9", r).unwrap();
        assert!(info.available);
        assert_eq!(info.notes, "");
        assert_eq!(info.published_at, None);
        assert!(parse_release(r#"{"message":"Not Found"}"#).is_err());
        assert!(parse_release("<html>").is_err());
        let bad_tag =
            parse_release(r#"{"tag_name":"latest","html_url":"https://github.com/x"}"#).unwrap();
        assert!(evaluate("0.1.0", bad_tag).is_err());
    }

    #[test]
    fn keeps_the_notes_of_newer_versions() {
        let body = "## Version 0.1.10\n\n### New\n- a\n\n## Version 0.1.9\n\n- b\n\n## Version 0.1.8\n\n- c";
        assert_eq!(
            notes_since(body, "0.1.8"),
            "## Version 0.1.10\n\n### New\n- a\n\n## Version 0.1.9\n\n- b"
        );
        assert_eq!(
            notes_since(body, "0.1.9"),
            "## Version 0.1.10\n\n### New\n- a"
        );
        assert_eq!(notes_since("Installers.\n- x", "0.1.8"), "Installers.\n- x");
        // CHANGELOG headings too; Unreleased isn't a version.
        let file = "## [Unreleased]\n\n- u\n\n## [0.1.10] - 2026-10-10\n\n- a\n\n## [0.1.9] - 2026-10-09\n\n- b";
        assert_eq!(
            notes_since(file, "0.1.9"),
            "## [0.1.10] - 2026-10-10\n\n- a"
        );
    }

    #[test]
    fn reads_changelog_headings() {
        assert_eq!(heading_version("## Version 0.1.10"), Some("0.1.10"));
        assert_eq!(heading_version("## [0.1.10] - 2026-10-10"), Some("0.1.10"));
        assert_eq!(heading_version("## [Unreleased]"), Some("Unreleased"));
        assert_eq!(heading_version("### Nuevo"), None);
        assert_eq!(heading_version("# Cambios"), None);
    }

    #[test]
    fn only_translated_languages_fetch_notes() {
        assert_eq!(translated_lang(Some("es")), Some("es"));
        assert_eq!(translated_lang(Some("pt-BR")), Some("pt"));
        assert_eq!(translated_lang(Some("FR")), Some("fr"));
        assert_eq!(translated_lang(Some("zh-TW")), Some("zh"));
        assert_eq!(translated_lang(Some("ja")), Some("ja"));
        assert_eq!(translated_lang(Some("en")), None);
        assert_eq!(translated_lang(Some("../x")), None);
        assert_eq!(translated_lang(None), None);
    }

    #[test]
    fn localizes_the_versions_since_the_installed_one() {
        let md = "# Cambios\n\n## [0.1.11] - 2026-10-20\n\n- futura\n\n## [0.1.10] - 2026-10-10\n\n### Nuevo\n- a\n\n\
                  ## [0.1.9] - 2026-10-09\n\n### Correcciones\n- b\n\n## [0.1.8] - 2026-10-01\n\n- c\n";
        assert_eq!(
            localized_notes(md, "0.1.10", "0.1.8", "").as_deref(),
            Some(
                "## Version 0.1.10\n\n### Nuevo\n- a\n\n## Version 0.1.9\n\n### Correcciones\n- b"
            )
        );
        assert_eq!(
            localized_notes(md, "0.1.10", "0.1.9", "").as_deref(),
            Some("## Version 0.1.10\n\n### Nuevo\n- a")
        );
        // The translation doesn't have the offered version: English notes.
        assert_eq!(localized_notes(md, "0.1.12", "0.1.9", ""), None);
        assert_eq!(
            localized_notes("<html>404</html>", "0.1.10", "0.1.9", ""),
            None
        );
        // At most RECENT_MAX versions.
        let many: String = (1..=8)
            .rev()
            .map(|n| format!("## [0.2.{n}] - 2026-01-0{n}\n\n- v{n}\n\n"))
            .collect();
        let notes = localized_notes(&many, "0.2.8", "0.1.0", "").unwrap();
        assert_eq!(notes.matches("## Version ").count(), RECENT_MAX);
        assert!(
            notes.starts_with("## Version 0.2.8")
                && notes.contains("## Version 0.2.4")
                && !notes.contains("0.2.3")
        );
    }

    #[test]
    fn older_versions_missing_from_a_translation_come_in_english() {
        // A language added in 1.0.1: its file starts there.
        let md =
            "# 変更履歴\n\n## [1.0.2] - 2026-11-02\n\n- 二\n\n## [1.0.1] - 2026-11-01\n\n- 一\n";
        let english = "## Version 1.0.2\n\n- two\n\n## Version 1.0.1\n\n- one\n\n## Version 1.0.0\n\n- zero\n\n## Version 0.1.14\n\n- old";
        assert_eq!(
            localized_notes(md, "1.0.2", "0.1.14", english).as_deref(),
            Some("## Version 1.0.2\n\n- 二\n\n## Version 1.0.1\n\n- 一\n\n## Version 1.0.0\n\n- zero")
        );
        // Without the offered version the whole English notes stay.
        assert_eq!(localized_notes(md, "1.0.3", "1.0.0", english), None);
    }

    #[test]
    fn truncates_long_notes_on_a_char_boundary() {
        assert_eq!(truncate("ñandú", 10), "ñandú");
        assert_eq!(truncate("ñandú ñandú", 6), "ñandú…");
        assert_eq!(
            truncate(&"á".repeat(NOTES_MAX + 1000), NOTES_MAX)
                .chars()
                .count(),
            NOTES_MAX + 1
        );
    }

    #[test]
    fn detects_the_placeholder_key() {
        assert!(is_placeholder_pubkey(PUBKEY_PLACEHOLDER));
        assert!(is_placeholder_pubkey(""));
        assert!(is_placeholder_pubkey("  "));
        assert!(!is_placeholder_pubkey(
            "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEM2M0U0QzU3MTZBMTY2QUQKUldTdFpxRVdWMHcreGp2MWg2RDZaRVd1YXFwekNKMDdlV0VWb3JLMnZoeituaXRVdkR0andNU24K"
        ));
    }

    #[test]
    fn the_shipped_config_has_a_real_key_and_no_updater_artifacts() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let updater = &conf["plugins"]["updater"];
        let key = updater["pubkey"].as_str().unwrap();
        assert!(
            !is_placeholder_pubkey(key),
            "tauri.conf.json carries the placeholder key"
        );
        use base64::Engine;
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(key)
            .unwrap();
        assert!(String::from_utf8(decoded)
            .unwrap()
            .starts_with("untrusted comment: minisign public key"));
        assert_eq!(
            updater["endpoints"][0],
            "https://update.dbine.com/{{target}}/{{arch}}/{{current_version}}/latest.json"
        );
        assert_eq!(updater["requireSignedVersion"], true);
        // What the plugin reads at startup (a bad config panics there).
        let parsed: tauri_plugin_updater::Config = serde_json::from_value(updater.clone()).unwrap();
        assert!(parsed.require_signed_version);
        assert_eq!(parsed.endpoints.len(), 1);
        // Signing needs the private key: only release builds turn it on
        // (tauri.updater.conf.json), or every other build would fail.
        assert_eq!(conf["bundle"]["createUpdaterArtifacts"], false);
        let release: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.updater.conf.json")).unwrap();
        assert_eq!(release["bundle"]["createUpdaterArtifacts"], true);
    }

    #[test]
    fn the_portable_exe_updates_itself_unless_its_folder_is_read_only() {
        use tauri::utils::config::BundleType::*;
        assert_eq!(windows_block(true, true, None), None);
        assert_eq!(windows_block(true, false, None), Some("portable_location"));
        assert_eq!(windows_block(false, true, Some(Nsis)), None);
        assert_eq!(windows_block(false, true, Some(Msi)), Some("package"));
        assert_eq!(windows_block(false, true, None), Some("package"));
    }

    #[test]
    fn only_the_portable_exe_asks_for_the_portable_entry() {
        assert_eq!(updater_target(true), Some("windows-x86_64-portable-zst"));
        assert_eq!(updater_target(false), None);
    }

    #[test]
    fn self_update_only_from_an_installed_mac_app() {
        assert!(mac_location_ok(
            "/Applications/DBine.app/Contents/MacOS/dbine"
        ));
        assert!(mac_location_ok(
            "/Users/ana/Apps/DBine.app/Contents/MacOS/dbine"
        ));
        assert!(!mac_location_ok("/Users/ana/src/DBine/target/debug/dbine"));
        assert!(!mac_location_ok(
            "/Volumes/DBine/DBine.app/Contents/MacOS/dbine"
        ));
        assert!(!mac_location_ok(
            "/private/var/folders/xy/T/AppTranslocation/1234-ABCD/d/DBine.app/Contents/MacOS/dbine"
        ));
    }

    #[test]
    fn tag_urls_are_release_pages() {
        assert_eq!(
            tag_url("0.1.4"),
            "https://github.com/addlayer-io/dbine/releases/tag/v0.1.4"
        );
        assert!(tag_url("0.1.4").starts_with(RELEASES_PREFIX));
    }

    #[test]
    fn bad_signatures_read_as_such() {
        use tauri_plugin_updater::Error as E;
        let sig = download_error(&E::MissingSignedVersion);
        assert_eq!(sig.to_string(), "la firma de la actualización no es válida");
        let sig = download_error(&E::SignedVersionMismatch {
            signed: "0.1.3".into(),
            announced: "0.1.4".into(),
        });
        assert_eq!(sig.to_string(), "la firma de la actualización no es válida");
        let net = download_error(&E::Network(
            "Download request failed with status: 404".into(),
        ));
        assert!(net
            .to_string()
            .starts_with("no se pudo descargar la actualización: "));
    }

    /// Against the real GitHub API: `cargo test -p dbine updates -- --ignored`.
    #[test]
    #[ignore = "network"]
    fn live_latest_release() {
        dbine_tls::install_default_provider();
        let release = tauri::async_runtime::block_on(fetch_latest()).unwrap();
        println!(
            "latest release: {} {} {:?}",
            release.tag_name, release.html_url, release.published_at
        );
        let latest = release.tag_name.trim_start_matches('v').to_string();
        let again = || release.clone();
        let old = evaluate("0.1.1", again()).unwrap();
        println!("0.1.1 -> {old:?}");
        assert!(old.available);
        assert!(old.url.starts_with(RELEASES_PREFIX));
        let same = evaluate(&latest, again()).unwrap();
        println!("{latest} -> available={}", same.available);
        assert!(!same.available);
        if latest == "0.1.2" {
            assert!(!evaluate("0.1.2", again()).unwrap().available);
        }
    }
}

#[cfg(test)]
mod install_id_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_id_is_32_lowercase_hex_and_different_each_time() {
        let (a, b) = (new_install_id(), new_install_id());
        assert!(valid_install_id(&a));
        assert_ne!(a, b);
        assert!(!valid_install_id("ABCDEF0123456789abcdef0123456789"));
        assert!(!valid_install_id("short"));
    }

    #[test]
    fn it_is_on_by_default_and_off_by_setting_or_environment() {
        assert!(!install_id_off(None, None, None));
        assert!(!install_id_off(Some(&json!(true)), Some("0"), Some("1")));
        assert!(install_id_off(Some(&json!(false)), None, None));
        assert!(install_id_off(None, Some("1"), None));
        assert!(!install_id_off(None, Some(""), None));
        assert!(install_id_off(None, None, Some("off")));
        assert!(!install_id_off(None, None, Some("1")));
    }

    #[test]
    fn the_endpoint_with_an_id_keeps_the_plugin_variables() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let plain = conf["plugins"]["updater"]["endpoints"][0].as_str().unwrap();
        let with = endpoint_with_id(&"ab".repeat(16), "26.0", Some("es"));
        let bare = with.replace(&format!("/{}", "ab".repeat(16)), "");
        assert_eq!(bare.split('?').next().unwrap(), plain);
        assert!(with.ends_with("/latest.json?v=26.0&l=es"), "{with}");
        assert!(with.parse::<reqwest::Url>().is_ok());
    }

    #[test]
    fn the_system_version_and_language_are_cleaned_for_the_address() {
        assert_eq!(clean_os_version("ubuntu 24.04"), "ubuntu-24.04");
        assert_eq!(clean_os_version("10.0.26100"), "10.0.26100");
        assert_eq!(clean_os_version("a&b=c/d?e#f"), "abcdef");
        assert_eq!(clean_os_version(&"9".repeat(80)).len(), 32);
        assert_eq!(clean_lang(Some("pt-BR")), "pt-BR");
        assert_eq!(clean_lang(Some("es")), "es");
        assert_eq!(clean_lang(Some("es&x=1")), "");
        assert_eq!(clean_lang(Some("EN")), "");
        assert_eq!(clean_lang(None), "");
        let url = endpoint_with_id(&"ab".repeat(16), "x&y", Some("e s"));
        assert!(url.ends_with("latest.json?v=xy&l="), "{url}");
    }
}
