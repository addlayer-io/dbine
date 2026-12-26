//! Driver updates: drivers are released apart from the app, and an
//! installed app picks up new versions of the drivers it already has
//! (docs/on-demand-drivers.md).
//!
//! The catalog the app carries is each driver crate's floor: the version it
//! was released with, always available. The signed index
//! (`index-<target>.json` + `.sig`, beside the hosts) lists every version
//! published; [`index::resolve`] picks the one to run. The index is fetched
//! a little after start, every 6 hours and on demand, verified with the
//! updater's key and cached; a connection never waits for it.
//!
//! A check asks for `index-<target>.json.gz` first (the same signed bytes,
//! gzipped; releases published before it have only the plain file) and only
//! if it changed: the `ETag` / `Last-Modified` of the cached copy go along,
//! and a 304 keeps it. The signature is checked over the unpacked bytes, as
//! for the plain file. In memory each version keeps its manifest as raw
//! text, and only for the versions this app could run ([`Updater::prune`]).
//!
//! A newer version of an installed driver downloads in the background and
//! becomes active when it's complete: the next connection starts its host
//! while open sessions stay on the old one. A host that fails to start, or
//! says it's another version, is marked bad here and the previous version
//! (or the floor) takes its place.
//!
//! - `DBINE_DRIVERS_DIR`: the hosts are in that folder (no internet); the
//!   floor only, nothing is fetched.
//! - `DBINE_DRIVERS_INDEX_URL`: another index (a mirror, local tests); its
//!   files are next to it. Signed all the same.
//! - `DBINE_DRIVERS_PUBKEY` (debug builds only): another key, for tests
//!   with a throwaway one.

use crate::index::{self, Choice, DriverId, Index, IndexEntry};
use crate::install::{self, exe_name, Catalog, HostAsset};
use crate::proto::DriverMeta;
use crate::remote::{HostSource, Launcher, Target};
use crate::state::{write_atomic, LocalState};
use async_trait::async_trait;
use dbine_driver::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const INDEX_URL_ENV: &str = "DBINE_DRIVERS_INDEX_URL";
pub const PUBKEY_ENV: &str = "DBINE_DRIVERS_PUBKEY";

/// When the first check runs after start, and how often after it.
const FIRST_CHECK: Duration = Duration::from_secs(10);
const EVERY: Duration = Duration::from_secs(6 * 3600);

/// What the settings page says about a driver crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PkgStatus {
    UpToDate,
    /// A newer version is downloading in the background.
    Downloading,
    /// A newer version is ready: the next connection uses it (open ones
    /// stay on the running one).
    ReadyNextConnection,
    /// There's a newer version, for a newer app.
    NeedsApp {
        min_app: String,
    },
    /// The version `from` failed (`reason`, "user" when the user went
    /// back) and the one before it runs.
    RolledBack {
        from: String,
        reason: String,
    },
    /// The version in use has options this session didn't load: restart.
    RestartForNewOptions,
}

/// A driver crate, for the settings page.
#[derive(Debug, Clone, Serialize)]
pub struct PkgInfo {
    /// The version in use (plain semver), or the one a download would get.
    pub version: String,
    /// Bytes on disk of the version in use, when installed.
    pub installed: Option<u64>,
    /// The newest this app can run (plain semver).
    pub available: String,
    /// Download size of `available`.
    pub size: u64,
    /// The version a rollback goes back to (plain semver).
    pub previous: Option<String>,
    pub status: PkgStatus,
    /// The app version a newer driver needs.
    pub min_app_needed: Option<String>,
}

/// Plain semver of a driver id ("1.2.0+p1.e3" → "1.2.0").
pub fn plain(id: &str) -> String {
    id.split('+').next().unwrap_or_default().to_string()
}

/// A version's manifest as published (raw JSON); none once
/// [`Updater::prune`] dropped it (this app never reads it).
type Manifest = Option<Box<RawValue>>;

/// What the server said about the index in use (`ETag`, `Last-Modified`),
/// saved beside the cached copy: the next check asks for it only if it
/// changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Validators {
    /// Where it came from (the `.gz` or the plain file).
    url: String,
    /// The `seq` of the index they describe: they go with that copy only.
    seq: u64,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    last_modified: Option<String>,
}

struct Inner {
    state: LocalState,
    index: Option<Index<Manifest>>,
    /// The index's, when the server gave any.
    validators: Option<Validators>,
    downloading: HashSet<String>,
}

pub struct Updater {
    catalog: Catalog,
    /// What the floors' drivers say about themselves: parsed, and as
    /// published with their crate (to compare with other versions').
    metas: Vec<DriverMeta>,
    raw: Vec<(String, Box<RawValue>)>,
    dir: PathBuf,
    app: semver::Version,
    pubkey: String,
    index_url: Option<String>,
    /// `DBINE_DRIVERS_DIR` when the updater was built (see [`Updater::fixed_dir`]).
    fixed_dir: Option<PathBuf>,
    inner: Mutex<Inner>,
    /// Driver crate → the manifest (JSON) its drivers were loaded from at
    /// start.
    loaded: Mutex<HashMap<String, String>>,
    launchers: Mutex<HashMap<String, Arc<Launcher>>>,
    on_change: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Updater {
    /// The updater of the catalog the app carries (`plugins.json`: the
    /// floors, and their drivers' manifests), parsed once. An unreadable
    /// one leaves no downloadable drivers.
    pub fn from_catalog(json: &str) -> Arc<Updater> {
        #[derive(Deserialize)]
        struct Manifests {
            drivers: Vec<Box<RawValue>>,
        }
        // Two passes: `RawValue` can't be read through `#[serde(flatten)]`.
        let file = serde_json::from_str::<Catalog>(json)
            .and_then(|c| Ok((c, serde_json::from_str::<Manifests>(json)?.drivers)));
        let (catalog, raw) = file.unwrap_or_else(|e| {
            tracing::error!("catálogo de drivers ilegible: {e}");
            (Catalog::default(), Vec::new())
        });
        Updater::new(catalog, raw)
    }

    /// The updater of `catalog` (its floors), whose drivers' manifests are
    /// `raw` (as the app carries them), reading the environment.
    pub fn new(catalog: Catalog, raw: Vec<Box<RawValue>>) -> Arc<Updater> {
        let pubkey = match std::env::var(PUBKEY_ENV) {
            Ok(k) if cfg!(debug_assertions) && !k.is_empty() => k,
            _ => index::UPDATER_PUBKEY.to_string(),
        };
        let index_url = std::env::var(INDEX_URL_ENV)
            .ok()
            .filter(|u| !u.is_empty())
            .or_else(|| {
                (!catalog.base_url.is_empty()).then(|| {
                    format!(
                        "{}/index-{}.json",
                        catalog.base_url.trim_end_matches('/'),
                        catalog.target
                    )
                })
            });
        let fixed_dir = std::env::var_os("DBINE_DRIVERS_DIR").map(PathBuf::from);
        let app = semver::Version::parse(env!("CARGO_PKG_VERSION"))
            .unwrap_or_else(|_| semver::Version::new(0, 0, 0));
        Updater::with(
            catalog,
            raw,
            install::hosts_dir(),
            app,
            pubkey,
            index_url,
            fixed_dir,
        )
    }

    pub fn with(
        catalog: Catalog,
        raw: Vec<Box<RawValue>>,
        dir: PathBuf,
        app: semver::Version,
        pubkey: String,
        index_url: Option<String>,
        fixed_dir: Option<PathBuf>,
    ) -> Arc<Updater> {
        #[derive(Deserialize)]
        struct Package {
            package: String,
        }
        let mut metas = Vec::new();
        let raw = raw
            .into_iter()
            .map(|m| {
                let package = match serde_json::from_str::<DriverMeta>(m.get()) {
                    Ok(meta) => {
                        let package = meta.package.clone();
                        metas.push(meta);
                        package
                    }
                    Err(_) => serde_json::from_str::<Package>(m.get())
                        .map(|p| p.package)
                        .unwrap_or_default(),
                };
                (package, m)
            })
            .collect();
        let state = LocalState::load(&dir.join("state.json"));
        let mut up = Updater {
            catalog,
            metas,
            raw,
            dir,
            app,
            pubkey,
            index_url,
            fixed_dir,
            inner: Mutex::new(Inner {
                state,
                index: None,
                validators: None,
                downloading: HashSet::new(),
            }),
            loaded: Mutex::new(HashMap::new()),
            launchers: Mutex::new(HashMap::new()),
            on_change: OnceLock::new(),
        };
        if up.fixed_dir.is_none() {
            if let Some((index, validators)) = up.load_cached() {
                let inner = up.inner.get_mut().unwrap();
                inner.index = Some(index);
                inner.validators = validators;
            }
        }
        Arc::new(up)
    }

    /// The folder the hosts are taken from, with no download or check: the
    /// floor only. `DBINE_DRIVERS_DIR`, or the folder set in Settings (which
    /// can change while the app runs).
    fn fixed_dir(&self) -> Option<PathBuf> {
        self.fixed_dir.clone().or_else(install::drivers_dir)
    }

    /// The catalog the app carries.
    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    /// The driver crates the catalog's manifests are of, sorted.
    pub fn manifest_packages(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .raw
            .iter()
            .map(|(p, _)| p.clone())
            .filter(|p| !p.is_empty())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// The names of the drivers `package` serves (SQL Server, Azure SQL…).
    pub fn driver_names(&self, package: &str) -> Vec<String> {
        self.metas
            .iter()
            .filter(|m| m.package == package)
            .map(|m| m.info.name.to_string())
            .collect()
    }

    /// Called whenever what [`Updater::info`] says may have changed.
    pub fn set_on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_change.set(Box::new(f));
    }

    fn changed(&self) {
        if let Some(f) = self.on_change.get() {
            f();
        }
    }

    /// The oldest index `seq` accepted: the last one accepted here (`seen`)
    /// or the one the app was released with, whichever is newer.
    fn min_seq(&self, seen: u64) -> u64 {
        seen.max(self.catalog.min_index_seq)
    }

    /// The cached index, its signature and what the server said about it.
    fn cache_paths(&self) -> (PathBuf, PathBuf, PathBuf) {
        let name = format!("index-{}.json", self.catalog.target);
        (
            self.dir.join(&name),
            self.dir.join(format!("{name}.sig")),
            self.dir.join(format!("{name}.etag")),
        )
    }

    /// The cached index, if it still verifies (and isn't older than the
    /// last one accepted), pruned, with its validators.
    fn load_cached(&self) -> Option<(Index<Manifest>, Option<Validators>)> {
        let seq = self.min_seq(self.inner.lock().unwrap().state.seq);
        let (path, sig, etag) = self.cache_paths();
        let bytes = std::fs::read(path).ok()?;
        let sig = std::fs::read_to_string(sig).ok()?;
        let mut index = match index::verify_as(&bytes, &sig, &self.pubkey, seq, index::now()) {
            Ok(i) if i.target == self.catalog.target => i,
            Ok(i) => {
                tracing::warn!(target: "dbine_plugin", "índice de drivers en caché de otra plataforma ({})", i.target);
                return None;
            }
            Err(e) => {
                tracing::warn!(target: "dbine_plugin", "índice de drivers en caché descartado: {e}");
                return None;
            }
        };
        drop(bytes);
        self.prune(&mut index, &self.inner.lock().unwrap().state);
        let validators = std::fs::read(etag)
            .ok()
            .and_then(|b| serde_json::from_slice::<Validators>(&b).ok())
            .filter(|v| v.seq == index.seq);
        Some((index, validators))
    }

    /// Drop the manifests this app never reads, once the index verified.
    /// It reads only the manifest of the version a driver crate runs or
    /// would download: the active and previous ones (`state`), and those
    /// [`index::resolve`] can pick (same protocol and epoch as the floor,
    /// not older, not yanked, `min_app` met; whatever fails here later
    /// aside, so a rollback still finds its manifest). The floor's comes
    /// from the catalog. Every entry stays, only its manifest goes.
    fn prune(&self, index: &mut Index<Manifest>, state: &LocalState) {
        for (package, versions) in index.drivers.iter_mut() {
            let floor = self.floor(package);
            let line = floor.as_deref().and_then(DriverId::parse);
            let p = state.packages.get(package);
            for (key, entry) in versions.iter_mut() {
                let in_use = p.is_some_and(|p| {
                    p.active.as_deref() == Some(key.as_str())
                        || p.previous.as_deref() == Some(key.as_str())
                });
                let pickable = floor.as_deref() != Some(key.as_str())
                    && line
                        .as_ref()
                        .zip(DriverId::parse(key))
                        .is_some_and(|(f, id)| id.same_line(f) && id.version >= f.version)
                    && !entry.is_yanked()
                    && entry.runs_on(&self.app);
                if !in_use && !pickable {
                    entry.manifest = None;
                }
            }
        }
    }

    fn save(&self, inner: &Inner) {
        if let Err(e) = inner.state.save(&self.dir.join("state.json")) {
            tracing::warn!(target: "dbine_plugin", "no se pudo guardar el estado de los drivers: {e}");
        }
    }

    pub fn packages(&self) -> Vec<String> {
        let mut v: Vec<String> = self.catalog.hosts.keys().cloned().collect();
        v.sort();
        v
    }

    pub fn floor(&self, package: &str) -> Option<String> {
        self.catalog.hosts.get(package).map(|h| h.version.clone())
    }

    fn exe(&self, package: &str, id: &str) -> PathBuf {
        self.dir.join(exe_name(package, id))
    }

    fn choice(&self, inner: &Inner, package: &str) -> Option<Choice<Manifest>> {
        let floor = DriverId::parse(&self.floor(package)?)?;
        let none = BTreeMap::new();
        let bad = inner
            .state
            .packages
            .get(package)
            .map(|p| &p.bad)
            .unwrap_or(&none);
        Some(index::resolve(
            &floor,
            inner.index.as_ref().and_then(|i| i.drivers.get(package)),
            &self.app,
            bad,
        ))
    }

    /// `id` can serve new connections: same protocol and epoch as the
    /// floor, not older, not bad, on disk.
    fn usable(&self, inner: &Inner, package: &str, id: &str) -> bool {
        let (Some(floor), Some(d)) = (
            self.floor(package).and_then(|f| DriverId::parse(&f)),
            DriverId::parse(id),
        ) else {
            return false;
        };
        let bad = inner
            .state
            .packages
            .get(package)
            .is_some_and(|p| p.bad.contains_key(id));
        d.same_line(&floor) && d.version >= floor.version && !bad && self.exe(package, id).is_file()
    }

    /// The version new connections use, if one is on disk: the active one,
    /// else the floor, else the previous one.
    fn active(&self, inner: &Inner, package: &str) -> Option<String> {
        let p = inner.state.packages.get(package);
        let floor = self.floor(package);
        [
            p.and_then(|p| p.active.clone()),
            floor,
            p.and_then(|p| p.previous.clone()),
        ]
        .into_iter()
        .flatten()
        .find(|id| self.usable(inner, package, id))
    }

    /// Any version of the driver is on disk.
    fn installed(&self, inner: &Inner, package: &str) -> bool {
        let p = inner.state.packages.get(package);
        [
            p.and_then(|p| p.active.clone()),
            self.floor(package),
            p.and_then(|p| p.previous.clone()),
        ]
        .into_iter()
        .flatten()
        .any(|id| self.exe(package, &id).is_file())
    }

    /// Where `id` of `package` is published: (base URL, asset).
    fn asset(&self, inner: &Inner, package: &str, id: &str) -> Option<(String, HostAsset)> {
        if self.floor(package).as_deref() == Some(id) {
            return Some((
                self.catalog.base_url.clone(),
                self.catalog.hosts.get(package)?.clone(),
            ));
        }
        let entry = inner.index.as_ref()?.drivers.get(package)?.get(id)?;
        let base = self.index_url.as_deref()?.rsplit_once('/')?.0.to_string();
        Some((base, HostAsset::from_entry(id, entry)))
    }

    /// The driver ids a crate serves and the engine it's named after.
    pub fn label(&self, package: &str) -> String {
        let metas: Vec<&DriverMeta> = self.metas.iter().filter(|m| m.package == package).collect();
        metas
            .iter()
            .find(|m| m.info.id == package)
            .or(metas.first())
            .map(|m| m.info.name.to_string())
            .unwrap_or_else(|| package.to_string())
    }

    fn driver_ids(&self, package: &str) -> Vec<String> {
        self.metas
            .iter()
            .filter(|m| m.package == package)
            .map(|m| m.info.id.to_string())
            .collect()
    }

    /// The manifest of `id`, as published (JSON).
    fn manifest(&self, inner: &Inner, package: &str, id: &str) -> Option<String> {
        if self.floor(package).as_deref() == Some(id) {
            let v: Vec<&str> = self
                .raw
                .iter()
                .filter(|(p, _)| p == package)
                .map(|(_, m)| m.get())
                .collect();
            return Some(format!("[{}]", v.join(",")));
        }
        let e: &IndexEntry<Manifest> = inner.index.as_ref()?.drivers.get(package)?.get(id)?;
        e.manifest.as_ref().map(|m| m.get().to_string())
    }

    /// The manifest of `id` isn't the one `package`'s drivers were loaded
    /// from (`loaded`): the same JSON, however it's written, is the same.
    fn new_options(&self, inner: &Inner, package: &str, id: &str, loaded: Option<&str>) -> bool {
        let (Some(now), Some(then)) = (self.manifest(inner, package, id), loaded) else {
            return false;
        };
        let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).ok();
        now != then && parse(&now) != parse(then)
    }

    /// What the drivers say about themselves, for this session: per crate,
    /// the version new connections will use (installed, or what a download
    /// would get), from the cached index; the floor's when it's unreadable.
    /// Called once, at start.
    pub fn startup_metas(&self) -> Vec<DriverMeta> {
        let inner = self.inner.lock().unwrap();
        let mut loaded = self.loaded.lock().unwrap();
        let mut out = Vec::new();
        for package in self.packages() {
            let floor = self.floor(&package).unwrap_or_default();
            let id = self
                .active(&inner, &package)
                .or_else(|| self.choice(&inner, &package).map(|c| c.id.to_string()))
                .unwrap_or(floor.clone());
            let theirs = (id != floor)
                .then(|| self.manifest(&inner, &package, &id))
                .flatten()
                .and_then(|v| {
                    serde_json::from_str::<Vec<DriverMeta>>(&v)
                        .ok()
                        .map(|m| (v, m))
                })
                .filter(|(_, m)| !m.is_empty() && m.iter().all(|x| x.package == package));
            match theirs {
                Some((v, m)) => {
                    loaded.insert(package.clone(), v);
                    out.extend(m);
                }
                None => {
                    if let Some(v) = self.manifest(&inner, &package, &floor) {
                        loaded.insert(package.clone(), v);
                    }
                    out.extend(self.metas.iter().filter(|m| m.package == package).cloned());
                }
            }
        }
        out
    }

    /// Remove the hosts nothing uses: per crate, keep the floor, the active
    /// and the previous version, and partial downloads of the floor and of
    /// the version the index picks. Call it at start.
    pub fn gc(&self) {
        if self.fixed_dir().is_some() {
            return;
        }
        install::gc(&self.dir, &self.keep_set());
    }

    fn keep_set(&self) -> HashSet<String> {
        let inner = self.inner.lock().unwrap();
        let mut keep = HashSet::new();
        for package in self.packages() {
            let p = inner.state.packages.get(&package);
            let floor = self.floor(&package);
            for id in [
                floor.clone(),
                p.and_then(|p| p.active.clone()),
                p.and_then(|p| p.previous.clone()),
            ]
            .into_iter()
            .flatten()
            {
                keep.insert(exe_name(&package, &id));
            }
            let picked = self.choice(&inner, &package).map(|c| c.id.to_string());
            for id in [floor, picked].into_iter().flatten() {
                if let Some((_, a)) = self.asset(&inner, &package, &id) {
                    keep.insert(format!("{}.part", a.file));
                }
            }
        }
        keep
    }

    /// The launcher of `package`'s host (one per crate).
    pub fn launcher(self: &Arc<Self>, package: &str) -> Arc<Launcher> {
        self.launchers
            .lock()
            .unwrap()
            .entry(package.to_string())
            .or_insert_with(|| {
                let source = Arc::new(PkgSource {
                    up: self.clone(),
                    package: package.to_string(),
                });
                Launcher::new(
                    package,
                    Some(dbine_driver::runtime::components_dir()),
                    source,
                )
            })
            .clone()
    }

    /// The host new connections to `package` use: the active version; on
    /// first use, download the one the index picks (the floor if that
    /// fails) and make it active.
    async fn resolve(&self, package: &str) -> Result<Target> {
        let label = self.label(package);
        if let Some(dir) = self.fixed_dir() {
            let floor = self.floor(package).ok_or_else(|| {
                Error::Unsupported(format!(
                    "el driver de {label} no se publica para esta plataforma"
                ))
            })?;
            let exe = dir.join(exe_name(package, &floor));
            return if exe.is_file() {
                Ok(Target {
                    exe,
                    id: None,
                    check_version: false,
                })
            } else {
                Err(Error::Connect(format!(
                    "no está el driver de {label} en la carpeta de drivers ({})",
                    exe.display()
                )))
            };
        }
        let floor = self.floor(package).ok_or_else(|| {
            Error::Unsupported(format!(
                "el driver de {label} no se publica para esta plataforma ({})",
                self.catalog.target
            ))
        })?;
        let target = |id: String| Target {
            exe: self.exe(package, &id),
            check_version: id != floor,
            id: Some(id),
        };
        let (active, picked) = {
            let inner = self.inner.lock().unwrap();
            let picked = self
                .choice(&inner, package)
                .map(|c| c.id.to_string())
                .filter(|id| *id != floor);
            (
                self.active(&inner, package),
                picked.and_then(|id| self.asset(&inner, package, &id).map(|a| (id, a))),
            )
        };
        if let Some(id) = active {
            return Ok(target(id));
        }
        if let Some((id, (base, asset))) = picked {
            match install::ensure_asset(
                &self.dir,
                &base,
                package,
                &asset,
                &label,
                self.driver_ids(package),
            )
            .await
            {
                Ok(_) => {
                    self.activate(package, &id);
                    return Ok(target(id));
                }
                Err(e) => {
                    tracing::warn!(target: "dbine_plugin", "driver «{package}» {id}: {e}; se usa {floor}")
                }
            }
        }
        let asset = self
            .catalog
            .hosts
            .get(package)
            .cloned()
            .ok_or_else(|| Error::State("sin catálogo".into()))?;
        install::ensure_asset(
            &self.dir,
            &self.catalog.base_url,
            package,
            &asset,
            &label,
            self.driver_ids(package),
        )
        .await?;
        self.activate(package, &floor);
        Ok(target(floor.clone()))
    }

    fn activate(&self, package: &str, id: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.state.activate(package, id);
        self.save(&inner);
        drop(inner);
        self.changed();
    }

    /// `id` of `package` doesn't work here (`reason`): never pick it again
    /// and, if it was the active one, go back to the previous one.
    pub fn mark_bad(&self, package: &str, id: &str, reason: &str) {
        let floor = self.floor(package);
        let mut inner = self.inner.lock().unwrap();
        let p = inner.state.pkg(package);
        p.bad.insert(id.to_string(), reason.to_string());
        if p.active.as_deref() == Some(id) {
            p.active = p.previous.take();
            p.rolled_back_from = Some(id.to_string());
        }
        self.save(&inner);
        drop(inner);
        // The floor stays: it's the last resort. A file in use stays too
        // (Windows); the next start's cleanup takes it.
        if floor.as_deref() != Some(id) {
            let _ = std::fs::remove_file(self.exe(package, id));
        }
        self.changed();
    }

    /// The user goes back from the version in use to the one before.
    pub fn rollback(&self, package: &str) -> std::result::Result<(), String> {
        let current = {
            let inner = self.inner.lock().unwrap();
            self.active(&inner, package)
        };
        let Some(current) = current else {
            return Err(format!(
                "el driver de {} no está descargado",
                self.label(package)
            ));
        };
        if self.floor(package).as_deref() == Some(current.as_str()) {
            return Err(format!(
                "el driver de {} ya está en la versión que trae la app",
                self.label(package)
            ));
        }
        self.mark_bad(package, &current, "user");
        Ok(())
    }

    /// Download `package` now (the settings page's "descargar").
    pub async fn install(&self, package: &str) -> Result<()> {
        self.resolve(package).await.map(|_| ())
    }

    /// Remove every version of `package` on disk.
    pub fn remove(&self, package: &str) -> std::io::Result<()> {
        let r = install::remove(&self.dir, package);
        let mut inner = self.inner.lock().unwrap();
        let p = inner.state.pkg(package);
        p.active = None;
        p.previous = None;
        p.rolled_back_from = None;
        self.save(&inner);
        drop(inner);
        self.changed();
        r
    }

    /// What the settings page shows for `package`.
    pub fn info(&self, package: &str) -> Option<PkgInfo> {
        let floor = self.floor(package)?;
        let inner = self.inner.lock().unwrap();
        let choice = self.choice(&inner, package)?;
        let available = choice.id.to_string();
        let active = self.active(&inner, package);
        let p = inner.state.packages.get(package);
        let size = self
            .asset(&inner, package, &available)
            .map(|(_, a)| a.size)
            .unwrap_or(0);
        let running = self
            .launchers
            .lock()
            .unwrap()
            .get(package)
            .and_then(|l| l.running_version());
        let loaded = self.loaded.lock().unwrap().get(package).cloned();
        let min_app_needed = choice.needs_app.as_ref().map(|(_, m)| m.clone());
        let status = if inner.downloading.contains(package) {
            PkgStatus::Downloading
        } else if let Some(from) = p
            .and_then(|p| p.rolled_back_from.clone())
            .filter(|f| active.as_deref() != Some(f.as_str()))
        {
            let reason = p
                .and_then(|p| p.bad.get(&from).cloned())
                .unwrap_or_default();
            PkgStatus::RolledBack {
                from: plain(&from),
                reason,
            }
        } else if running
            .as_ref()
            .zip(active.as_ref())
            .is_some_and(|(r, a)| r != a && self.fixed_dir().is_none())
        {
            PkgStatus::ReadyNextConnection
        } else if active
            .as_ref()
            .is_some_and(|a| self.new_options(&inner, package, a, loaded.as_deref()))
        {
            PkgStatus::RestartForNewOptions
        } else if let Some(m) = &min_app_needed {
            PkgStatus::NeedsApp { min_app: m.clone() }
        } else {
            PkgStatus::UpToDate
        };
        let in_use = active.clone().unwrap_or_else(|| available.clone());
        Some(PkgInfo {
            version: plain(&in_use),
            installed: active
                .as_ref()
                .and_then(|a| install::installed_size(&self.dir, package, a)),
            available: plain(&available),
            size,
            previous: active
                .filter(|a| *a != floor)
                .map(|_| p.and_then(|p| p.previous.clone()).unwrap_or(floor))
                .map(|x| plain(&x)),
            status,
            min_app_needed,
        })
    }

    /// Check now: fetch the index, verify and cache it, and download in the
    /// background the newer versions of the installed drivers. Returns once
    /// the index is in (not the downloads).
    pub async fn check(self: &Arc<Self>) -> std::result::Result<(), String> {
        if self.fixed_dir().is_some() || self.catalog.hosts.is_empty() {
            return Ok(());
        }
        let url = self
            .index_url
            .clone()
            .ok_or("no hay de dónde buscar actualizaciones de drivers")?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| e.to_string())?;
        let cached = self.inner.lock().unwrap().validators.clone();
        // The gzipped copy first; releases published before it have only
        // the plain file.
        let mut from = format!("{url}.gz");
        let mut got = fetch(&client, &from, cached.as_ref()).await?;
        if matches!(got, Fetched::NotFound) {
            from = url.clone();
            got = fetch(&client, &from, cached.as_ref()).await?;
        }
        let (body, etag, last_modified) = match got {
            Fetched::Body {
                bytes,
                etag,
                last_modified,
            } => (bytes, etag, last_modified),
            Fetched::NotModified => return self.unchanged(),
            Fetched::NotFound => return Err(format!("HTTP 404 ({from})")),
        };
        // The signature is of the plain bytes: checked once they're unpacked.
        let bytes = if body.starts_with(&GZIP_MAGIC) {
            gunzip(&body)?
        } else {
            body
        };
        let sig = fetch(&client, &format!("{url}.sig"), None).await?;
        let sig = match sig {
            Fetched::Body { bytes, .. } => String::from_utf8_lossy(&bytes).to_string(),
            _ => return Err(format!("HTTP 404 ({url}.sig)")),
        };
        let seq = self.min_seq(self.inner.lock().unwrap().state.seq);
        let mut index = index::verify_as(&bytes, &sig, &self.pubkey, seq, index::now())
            .map_err(|e| e.to_string())?;
        if index.target != self.catalog.target {
            return Err(format!(
                "el índice de drivers es de {}, no de {}",
                index.target, self.catalog.target
            ));
        }
        let validators = (etag.is_some() || last_modified.is_some()).then_some(Validators {
            url: from,
            seq: index.seq,
            etag,
            last_modified,
        });
        // The validators go last (and the old ones first): they never
        // describe another copy than the one beside them.
        let (path, sig_path, etag_path) = self.cache_paths();
        let cached = std::fs::create_dir_all(&self.dir)
            .and_then(|_| match std::fs::remove_file(&etag_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                r => r,
            })
            .and_then(|_| write_atomic(&path, &bytes))
            .and_then(|_| write_atomic(&sig_path, sig.as_bytes()))
            .and_then(|_| match &validators {
                Some(v) => write_atomic(&etag_path, &serde_json::to_vec(v)?),
                None => Ok(()),
            });
        if let Err(e) = cached {
            tracing::warn!(target: "dbine_plugin", "no se pudo guardar el índice de drivers: {e}");
        }
        drop(bytes);
        {
            let mut inner = self.inner.lock().unwrap();
            self.prune(&mut index, &inner.state);
            inner.state.seq = index.seq;
            inner.index = Some(index);
            inner.validators = validators;
            self.save(&inner);
        }
        self.changed();
        let me = self.clone();
        tokio::spawn(async move { me.download_updates().await });
        Ok(())
    }

    /// The server says the index in use is current (304): keep it while it
    /// hasn't expired, and go on as after a download.
    fn unchanged(self: &Arc<Self>) -> std::result::Result<(), String> {
        if let Some(i) = &self.inner.lock().unwrap().index {
            index::check_fresh(i, index::now()).map_err(|e| e.to_string())?;
        }
        self.changed();
        let me = self.clone();
        tokio::spawn(async move { me.download_updates().await });
        Ok(())
    }

    /// Per installed driver whose picked version isn't the active one: get
    /// it (one at a time) and make it active.
    async fn download_updates(&self) {
        let todo: Vec<(String, String, String, HostAsset)> = {
            let mut inner = self.inner.lock().unwrap();
            let mut todo = Vec::new();
            for package in self.packages() {
                if inner.downloading.contains(&package) || !self.installed(&inner, &package) {
                    continue;
                }
                let Some(choice) = self.choice(&inner, &package) else {
                    continue;
                };
                let id = choice.id.to_string();
                if self.active(&inner, &package).as_deref() == Some(id.as_str()) {
                    continue;
                }
                if let Some((base, asset)) = self.asset(&inner, &package, &id) {
                    todo.push((package, id, base, asset));
                }
            }
            for (p, ..) in &todo {
                inner.downloading.insert(p.clone());
            }
            todo
        };
        if todo.is_empty() {
            return;
        }
        self.changed();
        for (package, id, base, asset) in todo {
            let label = self.label(&package);
            let r =
                install::ensure_asset(&self.dir, &base, &package, &asset, &label, Vec::new()).await;
            {
                let mut inner = self.inner.lock().unwrap();
                inner.downloading.remove(&package);
                match r {
                    // Still the pick (a newer index may have come meanwhile).
                    Ok(_)
                        if self
                            .choice(&inner, &package)
                            .is_some_and(|c| c.id.to_string() == id) =>
                    {
                        tracing::info!(target: "dbine_plugin", "driver «{package}» {id} descargado: lo usan las conexiones nuevas");
                        inner.state.activate(&package, &id);
                        self.save(&inner);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        tracing::warn!(target: "dbine_plugin", "no se pudo actualizar el driver «{package}» a {id}: {e}")
                    }
                }
            }
            self.changed();
        }
    }

    /// The periodic check: a little after start, then every 6 hours.
    pub async fn run(self: Arc<Self>) {
        if self.fixed_dir().is_some() || self.catalog.hosts.is_empty() {
            return;
        }
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            if let Err(e) = self.check().await {
                tracing::info!(target: "dbine_plugin", "no se pudieron buscar actualizaciones de drivers: {e}");
            }
            tokio::time::sleep(EVERY).await;
        }
    }
}

/// What a GET of the index brought.
enum Fetched {
    Body {
        bytes: Vec<u8>,
        etag: Option<String>,
        last_modified: Option<String>,
    },
    /// 304: what `cached` describes is current.
    NotModified,
    NotFound,
}

/// GET `url`; only if it changed when `cached` are that URL's.
async fn fetch(
    client: &reqwest::Client,
    url: &str,
    cached: Option<&Validators>,
) -> std::result::Result<Fetched, String> {
    use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
    let cached = cached.filter(|v| v.url == url);
    let mut req = client.get(url);
    if let Some(v) = cached {
        if let Some(e) = &v.etag {
            req = req.header(IF_NONE_MATCH, e.as_str());
        }
        if let Some(m) = &v.last_modified {
            req = req.header(IF_MODIFIED_SINCE, m.as_str());
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| format!("¿hay conexión a internet? ({e})"))?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_MODIFIED && cached.is_some() {
        return Ok(Fetched::NotModified);
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(Fetched::NotFound);
    }
    if !status.is_success() {
        return Err(format!("HTTP {} ({url})", status.as_u16()));
    }
    let header = |h| {
        resp.headers()
            .get(h)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let (etag, last_modified) = (header(ETAG), header(LAST_MODIFIED));
    let bytes = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
    Ok(Fetched::Body {
        bytes,
        etag,
        last_modified,
    })
}

const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];

/// Far above any real index (10.7 MB in December 2026): a download that
/// unpacks past it is refused before anything else reads it.
const MAX_INDEX_BYTES: usize = 256 << 20;

/// Unpack the gzipped index.
fn gunzip(gz: &[u8]) -> std::result::Result<Vec<u8>, String> {
    gunzip_max(gz, MAX_INDEX_BYTES)
}

/// [`gunzip`], refusing more than `max` bytes.
fn gunzip_max(gz: &[u8], max: usize) -> std::result::Result<Vec<u8>, String> {
    use std::io::Read;
    let unreadable = |e: String| index::VerifyError::Parse(e).to_string();
    // The size gzip records (mod 4 GiB), only as a first allocation.
    let hint = gz
        .len()
        .checked_sub(4)
        .map(|n| u32::from_le_bytes([gz[n], gz[n + 1], gz[n + 2], gz[n + 3]]) as usize)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(hint.min(max));
    flate2::read::GzDecoder::new(gz)
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|e| unreadable(e.to_string()))?;
    if out.len() > max {
        return Err(unreadable(format!("> {max} B")));
    }
    Ok(out)
}

struct PkgSource {
    up: Arc<Updater>,
    package: String,
}

#[async_trait]
impl HostSource for PkgSource {
    async fn resolve(&self) -> Result<Target> {
        self.up.resolve(&self.package).await
    }
    fn bad(&self, id: &str, reason: &str) {
        self.up.mark_bad(&self.package, id, reason);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const FLOOR: &str = "1.0.0+p1.e3";

    fn catalog() -> Catalog {
        let asset = HostAsset {
            version: FLOOR.into(),
            file: "dbine-driver-pg-1.0.0+p1.e3-t.gz".into(),
            size: 10,
            sha256: "00".into(),
        };
        Catalog {
            target: "t".into(),
            base_url: "https://x/drivers".into(),
            hosts: HashMap::from([("pg".to_string(), asset)]),
            min_index_seq: 0,
        }
    }

    fn raw(v: serde_json::Value) -> Box<RawValue> {
        RawValue::from_string(v.to_string()).unwrap()
    }

    fn entry(file: &str, min_app: Option<&str>) -> IndexEntry<Manifest> {
        IndexEntry {
            file: file.into(),
            size: 20,
            sha256: "11".into(),
            manifest: Some(raw(serde_json::json!([{"package": "pg", "new": file}]))),
            min_app: min_app.map(str::to_string),
            yanked: None,
            published_at: None,
        }
    }

    fn updater(dir: &Path) -> Arc<Updater> {
        Updater::with(
            catalog(),
            vec![],
            dir.to_path_buf(),
            semver::Version::new(0, 2, 0),
            String::new(),
            Some("http://mirror/d/index-t.json".into()),
            None,
        )
    }

    fn with_index(up: &Updater, entries: &[(&str, IndexEntry<Manifest>)]) {
        let mut i = Index {
            target: "t".into(),
            schema: 2,
            seq: 1,
            expires: None,
            drivers: BTreeMap::new(),
        };
        i.drivers.insert(
            "pg".into(),
            entries
                .iter()
                .map(|(k, e)| (k.to_string(), e.clone()))
                .collect(),
        );
        up.inner.lock().unwrap().index = Some(i);
    }

    fn touch(dir: &Path, id: &str) {
        std::fs::write(dir.join(exe_name("pg", id)), b"x").unwrap();
    }

    #[test]
    fn active_falls_back_and_info_reports() {
        let dir = tempfile::tempdir().unwrap();
        let up = updater(dir.path());
        // Nothing on disk, no index: the floor, to download.
        let i = up.info("pg").unwrap();
        assert_eq!(
            (
                i.version.as_str(),
                i.installed,
                i.available.as_str(),
                i.size
            ),
            ("1.0.0", None, "1.0.0", 10)
        );
        assert_eq!(i.status, PkgStatus::UpToDate);

        with_index(
            &up,
            &[
                ("1.0.1+p1.e3", entry("f101", None)),
                ("1.0.2+p1.e3", entry("f102", Some("0.3.0"))),
            ],
        );
        let i = up.info("pg").unwrap();
        assert_eq!(
            (i.available.as_str(), i.size, i.min_app_needed.as_deref()),
            ("1.0.1", 20, Some("0.3.0"))
        );
        assert_eq!(
            i.status,
            PkgStatus::NeedsApp {
                min_app: "0.3.0".into()
            }
        );
        // Its files come from beside the index.
        let inner = up.inner.lock().unwrap();
        assert_eq!(
            up.asset(&inner, "pg", "1.0.1+p1.e3").unwrap().0,
            "http://mirror/d"
        );
        assert_eq!(
            up.asset(&inner, "pg", FLOOR).unwrap().0,
            "https://x/drivers"
        );
        drop(inner);

        // The floor on disk, 1.0.1 downloaded and active.
        touch(dir.path(), FLOOR);
        touch(dir.path(), "1.0.1+p1.e3");
        up.inner.lock().unwrap().state.activate("pg", FLOOR);
        up.inner.lock().unwrap().state.activate("pg", "1.0.1+p1.e3");
        let i = up.info("pg").unwrap();
        assert_eq!(
            (i.version.as_str(), i.installed, i.previous.as_deref()),
            ("1.0.1", Some(1), Some("1.0.0"))
        );

        // It fails: back to the floor, and it's never picked again.
        up.mark_bad("pg", "1.0.1+p1.e3", "exited");
        assert!(!dir.path().join(exe_name("pg", "1.0.1+p1.e3")).exists());
        let i = up.info("pg").unwrap();
        assert_eq!(
            (i.version.as_str(), i.available.as_str()),
            ("1.0.0", "1.0.0")
        );
        assert_eq!(
            i.status,
            PkgStatus::RolledBack {
                from: "1.0.1".into(),
                reason: "exited".into()
            }
        );
        // The state was saved.
        let saved = LocalState::load(&dir.path().join("state.json"));
        assert_eq!(saved.packages["pg"].active.as_deref(), Some(FLOOR));
        assert_eq!(saved.packages["pg"].bad["1.0.1+p1.e3"], "exited");
        // No going back from the floor.
        assert!(up.rollback("pg").is_err());
    }

    #[test]
    fn active_is_never_older_than_the_floor_nor_of_another_line() {
        let dir = tempfile::tempdir().unwrap();
        let up = updater(dir.path());
        touch(dir.path(), "0.9.0+p1.e3");
        touch(dir.path(), "1.5.0+p1.e2");
        up.inner.lock().unwrap().state.activate("pg", "0.9.0+p1.e3");
        up.inner.lock().unwrap().state.activate("pg", "1.5.0+p1.e2");
        let inner = up.inner.lock().unwrap();
        assert_eq!(up.active(&inner, "pg"), None);
        assert!(up.installed(&inner, "pg"));
        drop(inner);
        touch(dir.path(), FLOOR);
        assert_eq!(
            up.active(&up.inner.lock().unwrap(), "pg").as_deref(),
            Some(FLOOR)
        );
    }

    #[test]
    fn user_rollback_and_gc_keep_set() {
        let dir = tempfile::tempdir().unwrap();
        let up = updater(dir.path());
        with_index(
            &up,
            &[
                ("1.0.1+p1.e3", entry("f101", None)),
                ("1.0.2+p1.e3", entry("f102", None)),
            ],
        );
        for id in [FLOOR, "1.0.1+p1.e3", "1.0.2+p1.e3"] {
            touch(dir.path(), id);
            up.inner.lock().unwrap().state.activate("pg", id);
        }
        let keep = up.keep_set();
        let mut keep: Vec<&str> = keep.iter().map(String::as_str).collect();
        keep.sort();
        assert_eq!(
            keep,
            [
                "dbine-driver-pg-1.0.0+p1.e3",
                "dbine-driver-pg-1.0.0+p1.e3-t.gz.part",
                "dbine-driver-pg-1.0.1+p1.e3",
                "dbine-driver-pg-1.0.2+p1.e3",
                "f102.part"
            ]
        );
        up.gc();
        assert!(dir.path().join(exe_name("pg", "1.0.1+p1.e3")).exists());

        up.rollback("pg").unwrap();
        let i = up.info("pg").unwrap();
        assert_eq!(
            (i.version.as_str(), i.available.as_str()),
            ("1.0.1", "1.0.1")
        );
        assert_eq!(
            i.status,
            PkgStatus::RolledBack {
                from: "1.0.2".into(),
                reason: "user".into()
            }
        );
    }

    #[test]
    fn startup_metas_come_from_the_version_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let up = updater(dir.path());
        with_index(&up, &[("1.0.1+p1.e3", entry("f101", None))]);
        touch(dir.path(), "1.0.1+p1.e3");
        up.inner.lock().unwrap().state.activate("pg", "1.0.1+p1.e3");
        // Not a readable manifest (the test's is made up): the floor's (none here).
        assert!(up.startup_metas().is_empty());
        assert_eq!(up.loaded.lock().unwrap()["pg"], "[]");
        // The active one's manifest differs from what was loaded.
        assert_eq!(
            up.info("pg").unwrap().status,
            PkgStatus::RestartForNewOptions
        );
    }

    /// A host that greets as `version` and then reads until the end.
    #[cfg(unix)]
    fn fake_host_gz(version: &str) -> Vec<u8> {
        use std::io::Write;
        let mut ready = Vec::new();
        crate::proto::write_frame(
            &mut ready,
            &crate::proto::Ready {
                protocol: crate::proto::PROTOCOL,
                version: version.into(),
                drivers: vec![],
            },
        )
        .unwrap();
        let hex: String = ready[4..].iter().map(|b| format!("{b:02x}")).collect();
        let script = format!(
            "#!/bin/sh\nexec python3 -c '\nimport struct, sys\ni, o = sys.stdin.buffer, sys.stdout.buffer\n\
             def frame():\n    h = i.read(4)\n    if len(h) < 4: return None\n    return i.read(struct.unpack(\"<I\", h)[0])\n\
             frame()\nb = bytes.fromhex(\"{hex}\")\no.write(struct.pack(\"<I\", len(b)) + b); o.flush()\n\
             while frame() is not None: pass\n'\n"
        );
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(script.as_bytes()).unwrap();
        enc.finish().unwrap()
    }

    /// The requests a test server got: (path, its If-None-Match).
    type Log = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// A tiny HTTP server for `files` (path → bytes); its base URL.
    fn serve(files: HashMap<String, Vec<u8>>) -> String {
        serve_logged(files).0
    }

    /// A file's ETag on the test server: from its bytes.
    fn etag_of(b: &[u8]) -> String {
        let sum = b
            .iter()
            .fold(0u64, |a, x| a.wrapping_mul(31).wrapping_add(*x as u64));
        format!("\"{sum:x}-{}\"", b.len())
    }

    /// [`serve`], with an ETag per file (a 304 when If-None-Match is it),
    /// and every request logged.
    fn serve_logged(files: HashMap<String, Vec<u8>>) -> (String, Log) {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = Arc::new(Mutex::new(files));
        let log: Log = Arc::default();
        let requests = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let files = files.clone();
                let requests = requests.clone();
                std::thread::spawn(move || {
                    let mut r = std::io::BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let mut inm = None;
                    loop {
                        let mut h = String::new();
                        if r.read_line(&mut h).unwrap() == 0 || h == "\r\n" {
                            break;
                        }
                        if let Some((k, v)) = h.split_once(':') {
                            if k.eq_ignore_ascii_case("if-none-match") {
                                inm = Some(v.trim().to_string());
                            }
                        }
                    }
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    requests.lock().unwrap().push((path.clone(), inm.clone()));
                    let mut w = stream;
                    match files.lock().unwrap().get(&path) {
                        Some(b) if inm.as_deref() == Some(etag_of(b).as_str()) => {
                            let _ = write!(w, "HTTP/1.1 304 Not Modified\r\nETag: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", etag_of(b));
                        }
                        Some(b) => {
                            let _ = write!(w, "HTTP/1.1 200 OK\r\nETag: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", etag_of(b), b.len());
                            let _ = w.write_all(b);
                        }
                        None => {
                            let _ = write!(w, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        }
                    }
                });
            }
        });
        (base, log)
    }

    const TEST_PK: &str = include_str!("testdata/test.key.pub");

    /// The whole path: first use downloads the floor; the signed index
    /// brings 1.0.1 (1.0.2 needs a newer app, 1.0.3 is yanked), which
    /// downloads in the background and serves the next connection while
    /// the old host stays; restarting offline uses the cached index; an
    /// older index is refused.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn end_to_end_with_a_local_server() {
        use sha2::Digest;
        let dir = tempfile::tempdir().unwrap();
        let floor_gz = fake_host_gz(FLOOR);
        let sha = sha2::Sha256::digest(&floor_gz)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let mut files = HashMap::from([
            ("/floor/floor.gz".to_string(), floor_gz.clone()),
            (
                "/d/index-t.json".to_string(),
                include_bytes!("testdata/e2e-index.json").to_vec(),
            ),
            (
                "/d/index-t.json.sig".to_string(),
                include_bytes!("testdata/e2e-index.json.sig").to_vec(),
            ),
            (
                "/d/e2e-v101.gz".to_string(),
                include_bytes!("testdata/e2e-v101.gz").to_vec(),
            ),
        ]);
        let base = serve(files.clone());
        let catalog = || Catalog {
            target: "t".into(),
            base_url: format!("{base}/floor"),
            hosts: HashMap::from([(
                "pg".to_string(),
                HostAsset {
                    version: FLOOR.into(),
                    file: "floor.gz".into(),
                    size: floor_gz.len() as u64,
                    sha256: sha.clone(),
                },
            )]),
            min_index_seq: 0,
        };
        let app = semver::Version::new(0, 2, 0);
        let up = Updater::with(
            catalog(),
            vec![],
            dir.path().to_path_buf(),
            app.clone(),
            TEST_PK.into(),
            Some(format!("{base}/d/index-t.json")),
            None,
        );
        let launcher = up.launcher("pg");

        // First use, no index yet: the floor.
        let old = launcher.get().await.unwrap();
        assert_eq!(old.version(), FLOOR);
        let i = up.info("pg").unwrap();
        assert_eq!(
            (i.version.as_str(), i.status.clone()),
            ("1.0.0", PkgStatus::UpToDate)
        );
        assert!(i.installed.is_some());

        // The index: 1.0.1 downloads in the background.
        up.check().await.unwrap();
        let mut waited = 0;
        while up.info("pg").unwrap().version != "1.0.1" {
            assert!(waited < 100, "no update: {:?}", up.info("pg"));
            tokio::time::sleep(Duration::from_millis(100)).await;
            waited += 1;
        }
        let i = up.info("pg").unwrap();
        assert_eq!(
            (
                i.available.as_str(),
                i.previous.as_deref(),
                i.min_app_needed.as_deref()
            ),
            ("1.0.1", Some("1.0.0"), Some("9.0.0"))
        );
        assert_eq!(i.status, PkgStatus::ReadyNextConnection);

        // The next connection gets 1.0.1; the old host goes on.
        let new = launcher.get().await.unwrap();
        assert_eq!(new.version(), "1.0.1+p1.e3");
        assert!(old.is_alive() && !Arc::ptr_eq(&old, &new));
        assert_eq!(
            up.info("pg").unwrap().status,
            PkgStatus::NeedsApp {
                min_app: "9.0.0".into()
            }
        );

        // Restart offline: the cached index (it verifies) and the state.
        let offline = Updater::with(
            catalog(),
            vec![],
            dir.path().to_path_buf(),
            app.clone(),
            TEST_PK.into(),
            Some("http://127.0.0.1:1/d/index-t.json".into()),
            None,
        );
        let i = offline.info("pg").unwrap();
        assert_eq!(
            (i.version.as_str(), i.available.as_str()),
            ("1.0.1", "1.0.1")
        );
        assert!(offline.check().await.is_err());
        // The cleanup at start keeps the floor and both versions.
        offline.gc();
        assert!(
            dir.path().join(exe_name("pg", FLOOR)).is_file()
                && dir.path().join(exe_name("pg", "1.0.1+p1.e3")).is_file()
        );

        // A replayed older index (seq 100 < 200) is refused.
        files.insert(
            "/d/index-t.json".into(),
            include_bytes!("testdata/index-seq100.json").to_vec(),
        );
        files.insert(
            "/d/index-t.json.sig".into(),
            include_bytes!("testdata/index-seq100.json.sig").to_vec(),
        );
        let old_server = serve(files);
        let replay = Updater::with(
            catalog(),
            vec![],
            dir.path().to_path_buf(),
            app,
            TEST_PK.into(),
            Some(format!("{old_server}/d/index-t.json")),
            None,
        );
        let err = replay.check().await.unwrap_err();
        assert!(err.contains("más viejo"), "{err}");
        assert_eq!(replay.info("pg").unwrap().available, "1.0.1");

        // A fresh install (no state, no cache) released after seq 150 was
        // published refuses the older signed index too, and keeps its floor.
        let fresh = tempfile::tempdir().unwrap();
        let shipped = Catalog {
            min_index_seq: 150,
            ..catalog()
        };
        let replay = Updater::with(
            shipped,
            vec![],
            fresh.path().to_path_buf(),
            semver::Version::new(0, 2, 0),
            TEST_PK.into(),
            Some(format!("{old_server}/d/index-t.json")),
            None,
        );
        let err = replay.check().await.unwrap_err();
        assert!(err.contains("100 < 150"), "{err}");
        assert_eq!(replay.info("pg").unwrap().available, "1.0.0");
        // Released at that same seq: past the seq check (that fixture is
        // for another target, the next check).
        let at = Updater::with(
            Catalog {
                min_index_seq: 100,
                ..catalog()
            },
            vec![],
            fresh.path().to_path_buf(),
            semver::Version::new(0, 2, 0),
            TEST_PK.into(),
            Some(format!("{old_server}/d/index-t.json")),
            None,
        );
        let err = at.check().await.unwrap_err();
        assert!(err.contains("es de test"), "{err}");

        // A cached index that no longer verifies (another key) is ignored.
        let other_key = Updater::with(
            catalog(),
            vec![],
            dir.path().to_path_buf(),
            semver::Version::new(0, 2, 0),
            index::UPDATER_PUBKEY.into(),
            None,
            None,
        );
        assert_eq!(other_key.info("pg").unwrap().available, "1.0.0");
    }

    const E2E_INDEX: &[u8] = include_bytes!("testdata/e2e-index.json");
    const E2E_SIG: &[u8] = include_bytes!("testdata/e2e-index.json.sig");

    fn gz(bytes: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    /// The signed e2e index (seq 200) and its signature, served from `/d`.
    fn e2e_files(index_gz: Option<Vec<u8>>, plain: &[u8]) -> HashMap<String, Vec<u8>> {
        let mut files = HashMap::from([
            ("/d/index-t.json".to_string(), plain.to_vec()),
            ("/d/index-t.json.sig".to_string(), E2E_SIG.to_vec()),
        ]);
        if let Some(gz) = index_gz {
            files.insert("/d/index-t.json.gz".to_string(), gz);
        }
        files
    }

    /// An updater of the floor 1.0.0 (nothing on disk: a check downloads
    /// nothing) whose index is the one `base` serves.
    fn updater_at(dir: &Path, base: &str) -> Arc<Updater> {
        Updater::with(
            catalog(),
            vec![],
            dir.to_path_buf(),
            semver::Version::new(0, 2, 0),
            TEST_PK.into(),
            Some(format!("{base}/d/index-t.json")),
            None,
        )
    }

    fn requests(log: &Log) -> Vec<(String, Option<String>)> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    fn not_matched(path: &str) -> (String, Option<String>) {
        (path.to_string(), None)
    }

    /// The second check sends the ETag of the index it has and the 304
    /// keeps it: no index, no signature downloaded. A restart sends it
    /// too; without the cached copy there's nothing to compare with.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unchanged_index_is_not_downloaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let (base, log) = serve_logged(e2e_files(None, E2E_INDEX));
        let up = updater_at(dir.path(), &base);
        up.check().await.unwrap();
        assert_eq!(up.info("pg").unwrap().available, "1.0.1");
        // No .gz there (an older release): the plain file.
        assert_eq!(
            requests(&log),
            [
                not_matched("/d/index-t.json.gz"),
                not_matched("/d/index-t.json"),
                not_matched("/d/index-t.json.sig")
            ]
        );
        let etag = etag_of(E2E_INDEX);
        let conditional = [
            not_matched("/d/index-t.json.gz"),
            ("/d/index-t.json".to_string(), Some(etag.clone())),
        ];
        up.check().await.unwrap();
        assert_eq!(requests(&log), conditional);
        assert_eq!(up.info("pg").unwrap().available, "1.0.1");
        assert_eq!(
            std::fs::read(dir.path().join("index-t.json")).unwrap(),
            E2E_INDEX
        );

        // A restart: the cached index and its ETag.
        let again = updater_at(dir.path(), &base);
        assert_eq!(again.info("pg").unwrap().available, "1.0.1");
        again.check().await.unwrap();
        assert_eq!(requests(&log), conditional);

        // A 304 doesn't keep an index past its expiry.
        again.inner.lock().unwrap().index.as_mut().unwrap().expires = Some(1);
        let err = again.check().await.unwrap_err();
        assert!(err.contains("venció"), "{err}");
        requests(&log);

        // ETag of another copy than the cached one (another seq): unused.
        let saved = dir.path().join("index-t.json.etag");
        let mut v: Validators = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
        assert_eq!((v.seq, v.etag.as_deref()), (200, Some(etag.as_str())));
        v.seq = 199;
        std::fs::write(&saved, serde_json::to_vec(&v).unwrap()).unwrap();
        updater_at(dir.path(), &base).check().await.unwrap();
        assert_eq!(requests(&log)[1], not_matched("/d/index-t.json"));

        // No cached index: the whole file, whatever ETag is saved.
        std::fs::remove_file(dir.path().join("index-t.json")).unwrap();
        let fresh = updater_at(dir.path(), &base);
        assert_eq!(fresh.info("pg").unwrap().available, "1.0.0");
        fresh.check().await.unwrap();
        assert_eq!(requests(&log)[1], not_matched("/d/index-t.json"));
        assert_eq!(fresh.info("pg").unwrap().available, "1.0.1");
    }

    /// With the gzipped copy published, only it and the signature are
    /// downloaded; what's cached and verified is the plain, signed bytes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_gzipped_index_is_preferred() {
        let dir = tempfile::tempdir().unwrap();
        // The plain file isn't even valid here: it must not be read.
        let (base, log) = serve_logged(e2e_files(Some(gz(E2E_INDEX)), b"nope"));
        let up = updater_at(dir.path(), &base);
        up.check().await.unwrap();
        assert_eq!(
            requests(&log),
            [
                not_matched("/d/index-t.json.gz"),
                not_matched("/d/index-t.json.sig")
            ]
        );
        assert_eq!(up.info("pg").unwrap().available, "1.0.1");
        assert_eq!(
            std::fs::read(dir.path().join("index-t.json")).unwrap(),
            E2E_INDEX
        );
        // Next time, only if the .gz changed.
        up.check().await.unwrap();
        assert_eq!(
            requests(&log),
            [(
                "/d/index-t.json.gz".to_string(),
                Some(etag_of(&gz(E2E_INDEX)))
            )]
        );
        // A restart verifies the cached copy.
        let offline = Updater::with(
            catalog(),
            vec![],
            dir.path().to_path_buf(),
            semver::Version::new(0, 2, 0),
            TEST_PK.into(),
            None,
            None,
        );
        assert_eq!(offline.info("pg").unwrap().available, "1.0.1");
    }

    /// A gzipped index whose unpacked bytes aren't the signed ones is
    /// refused, with no fallback to the plain copy and nothing cached; so
    /// is one that isn't gzip, or unpacks past the limit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tampered_gzipped_index_is_refused() {
        let tampered = String::from_utf8(E2E_INDEX.to_vec())
            .unwrap()
            .replace("\"9.0.0\"", "\"0.1.0\"");
        assert_ne!(tampered.as_bytes(), E2E_INDEX);
        for (gzipped, error) in [
            (gz(tampered.as_bytes()), "firma"),
            (vec![0x1f, 0x8b, 8, 0, 1, 2, 3], "no se pudo leer"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (base, log) = serve_logged(e2e_files(Some(gzipped), E2E_INDEX));
            let up = updater_at(dir.path(), &base);
            let err = up.check().await.unwrap_err();
            assert!(err.contains(error), "{err}");
            assert!(!requests(&log).iter().any(|(p, _)| p == "/d/index-t.json"));
            assert_eq!(up.info("pg").unwrap().available, "1.0.0");
            assert!(up.inner.lock().unwrap().index.is_none());
            assert!(!dir.path().join("index-t.json").exists());
        }
        let big = gz(&[b' '; 1000]);
        assert_eq!(gunzip_max(&big, 1000).unwrap().len(), 1000);
        let err = gunzip_max(&big, 999).unwrap_err();
        assert!(err.contains("no se pudo leer"), "{err}");
    }

    /// Pruning drops only manifests the app never reads: every entry stays
    /// (resolve, sizes and downloads work as before) and the in-use,
    /// previous and pickable versions keep theirs.
    #[test]
    fn a_pruned_index_still_resolves_installs_and_updates() {
        let dir = tempfile::tempdir().unwrap();
        let up = updater(dir.path());
        let yanked = |mut e: IndexEntry<Manifest>| {
            e.yanked = Some("x".into());
            e
        };
        let entries = [
            ("0.9.0+p1.e3", entry("f090", None)),
            (FLOOR, entry("f100", None)),
            // The previous one, yanked since: still a rollback target.
            ("1.0.1+p1.e3", yanked(entry("f101", None))),
            ("1.0.2+p1.e3", entry("f102", None)),
            ("1.0.3+p1.e3", entry("f103", None)),
            ("1.0.4+p1.e3", entry("f104", Some("9.0.0"))),
            ("1.0.5+p1.e3", yanked(entry("f105", None))),
            ("2.0.0+p2.e3", entry("f200p2", None)),
            ("2.0.0+p1.e4", entry("f200e4", None)),
        ];
        let mut index = Index {
            target: "t".into(),
            schema: 2,
            seq: 1,
            expires: None,
            drivers: BTreeMap::from([
                (
                    "pg".to_string(),
                    entries
                        .iter()
                        .map(|(k, e)| (k.to_string(), e.clone()))
                        .collect::<BTreeMap<_, _>>(),
                ),
                (
                    "elsewhere".to_string(),
                    BTreeMap::from([("1.0.0+p1.e3".to_string(), entry("o", None))]),
                ),
            ]),
        };
        for id in ["1.0.1+p1.e3", "1.0.2+p1.e3"] {
            touch(dir.path(), id);
            up.inner.lock().unwrap().state.activate("pg", id);
        }
        let whole = index.clone();
        let state = up.inner.lock().unwrap().state.clone();
        up.prune(&mut index, &state);
        let kept = |pkg: &str| -> Vec<String> {
            index.drivers[pkg]
                .iter()
                .filter(|(_, e)| e.manifest.is_some())
                .map(|(k, _)| k.clone())
                .collect()
        };
        assert_eq!(kept("pg"), ["1.0.1+p1.e3", "1.0.2+p1.e3", "1.0.3+p1.e3"]);
        assert!(kept("elsewhere").is_empty());
        // Every entry, with its file, is still there; the pick is the same.
        assert_eq!(
            index.drivers["pg"]
                .values()
                .map(|e| &e.file)
                .collect::<Vec<_>>(),
            whole.drivers["pg"]
                .values()
                .map(|e| &e.file)
                .collect::<Vec<_>>()
        );
        let floor = DriverId::parse(FLOOR).unwrap();
        let app = semver::Version::new(0, 2, 0);
        let none = BTreeMap::new();
        let pick = |i: &Index<Manifest>| {
            let c = index::resolve(&floor, i.drivers.get("pg"), &app, &none);
            (
                c.id.to_string(),
                c.needs_app.map(|(i, m)| format!("{i} {m}")),
            )
        };
        assert_eq!(pick(&index), pick(&whole));
        assert_eq!(pick(&index).0, "1.0.3+p1.e3");

        up.inner.lock().unwrap().index = Some(index);
        let i = up.info("pg").unwrap();
        assert_eq!(
            (
                i.version.as_str(),
                i.available.as_str(),
                i.size,
                i.previous.as_deref(),
                i.min_app_needed.as_deref()
            ),
            ("1.0.2", "1.0.3", 20, Some("1.0.1"), Some("9.0.0"))
        );
        let inner = up.inner.lock().unwrap();
        // The update downloads from the index's folder.
        assert_eq!(
            up.asset(&inner, "pg", "1.0.3+p1.e3").unwrap().1.file,
            "f103"
        );
        // The manifests read: the active one, and the floor's from the catalog.
        assert!(up
            .manifest(&inner, "pg", "1.0.2+p1.e3")
            .unwrap()
            .contains("f102"));
        assert_eq!(up.manifest(&inner, "pg", FLOOR).unwrap(), "[]");
        drop(inner);
        // The active one fails: back to the previous one, manifest and all;
        // the newest is still the update.
        up.mark_bad("pg", "1.0.2+p1.e3", "exited");
        let inner = up.inner.lock().unwrap();
        assert_eq!(up.active(&inner, "pg").as_deref(), Some("1.0.1+p1.e3"));
        assert!(up
            .manifest(&inner, "pg", "1.0.1+p1.e3")
            .unwrap()
            .contains("f101"));
        assert_eq!(
            up.choice(&inner, "pg").unwrap().id.to_string(),
            "1.0.3+p1.e3"
        );
    }

    /// The pick after a signed index comes in keeps only its manifests.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_checked_index_is_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let (base, _) = serve_logged(e2e_files(Some(gz(E2E_INDEX)), E2E_INDEX));
        let up = updater_at(dir.path(), &base);
        up.check().await.unwrap();
        let kept = |up: &Updater| -> Vec<String> {
            up.inner.lock().unwrap().index.as_ref().unwrap().drivers["pg"]
                .iter()
                .filter(|(_, e)| e.manifest.is_some())
                .map(|(k, _)| k.clone())
                .collect()
        };
        // 1.0.2 needs app 9.0.0, 1.0.3 is yanked.
        assert_eq!(kept(&up), ["1.0.1+p1.e3"]);
        assert_eq!(
            kept(&updater_at(dir.path(), "http://127.0.0.1:1")),
            ["1.0.1+p1.e3"]
        );
    }
}
