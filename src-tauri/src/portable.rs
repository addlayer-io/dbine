//! The portable Windows exe (`DBine_x64-portable.exe`, docs/distribution.md):
//! the release's `dbine.exe` shipped on its own, with no installer around
//! it. It keeps the same data folders as the installed app and updates
//! itself by swapping its own file (commands/updates.rs), never by running
//! the NSIS setup, which would leave an installed copy behind.
//!
//! Only Windows calls it; the tests run everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::time::Duration;

use tauri::utils::config::BundleType;

/// This process is the portable exe: a Windows release build of DBine
/// itself (`identifier`, the app's, is the production one) that no
/// installer patched (the release ships the bundler's unpatched exe,
/// scripts/portable_exe.py). Another identity, such as the private
/// "DBine Test" build, never is: it would replace itself with production
/// DBine. Debug builds count only with `DBINE_PORTABLE=1`, to try the
/// self-update on Windows.
pub fn is_portable(identifier: &str) -> bool {
    portable_from(
        cfg!(windows),
        cfg!(debug_assertions),
        tauri::utils::platform::bundle_type(),
        forced(),
        identifier == crate::identifier::NEW_ID,
    )
}

#[cfg(debug_assertions)]
fn forced() -> bool {
    std::env::var("DBINE_PORTABLE").is_ok_and(|v| v == "1")
}

#[cfg(not(debug_assertions))]
fn forced() -> bool {
    false
}

pub(crate) fn portable_from(
    windows: bool,
    debug: bool,
    bundle: Option<BundleType>,
    forced: bool,
    production: bool,
) -> bool {
    windows && production && bundle.is_none() && (!debug || forced)
}

/// DBine can create and delete a file in `dir`.
pub fn folder_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".dbine-write-probe-{}", std::process::id()));
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    made && std::fs::remove_file(&probe).is_ok()
}

/// How many times a rename is tried, and the pause between tries: Windows
/// refuses it for a moment while something holds the file open, such as an
/// antivirus scanning the new exe just written (about 5 s in all).
const RENAME_ATTEMPTS: u32 = 10;
const RENAME_PAUSE: Duration = Duration::from_millis(500);

/// Puts `bytes` (the new, already verified exe) in place of `exe`, the
/// running one, which Windows lets a process rename but not overwrite. The
/// running copy is kept as `<exe>.old` until the next start removes it. If
/// any step fails, `exe` is put back as it was.
pub fn replace_self(exe: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = sibling(exe, ".new");
    let old = sibling(exe, ".old");
    let rename = |from: &Path, to: &Path| {
        retrying(RENAME_ATTEMPTS, RENAME_PAUSE, || std::fs::rename(from, to))
    };
    if let Err(e) = std::fs::write(&new, bytes) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    if let Err(e) = rename(&new, exe) {
        // Put the running copy back where it was.
        let _ = rename(&old, exe);
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    Ok(())
}

/// `op`, tried up to `attempts` times with `pause` between tries, until it
/// succeeds; the last error otherwise.
fn retrying<T>(
    attempts: u32,
    pause: Duration,
    mut op: impl FnMut() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut result = op();
    for _ in 1..attempts {
        if result.is_ok() {
            break;
        }
        std::thread::sleep(pause);
        result = op();
    }
    result
}

/// The file, in the app's data folder, that names the version whose swap
/// failed.
const FAILED_SWAP: &str = "portable-update-failed";

/// Remembers that swapping in `version` failed, so later runs show the
/// notice for it instead of downloading it again each time.
pub fn record_failed_swap(dir: &Path, version: &str) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::fs::write(dir.join(FAILED_SWAP), version);
}

/// Swapping in `version` failed before (`record_failed_swap`).
pub fn swap_failed_for(dir: &Path, version: &str) -> bool {
    std::fs::read_to_string(dir.join(FAILED_SWAP)).is_ok_and(|v| v.trim() == version)
}

/// Removes the copy a previous self-update set aside, if there is one.
pub fn cleanup_old(exe: &Path) {
    let _ = std::fs::remove_file(sibling(exe, ".old"));
}

/// `exe` with `suffix` appended to its file name: `x.exe` → `x.exe.old`.
fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    exe.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A fresh folder under the system's temp dir, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("dbine-portable-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
        fn exe(&self, name: &str, content: &str) -> PathBuf {
            let p = self.0.join(name);
            fs::write(&p, content).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    #[test]
    fn portable_only_for_an_unbundled_windows_release_build() {
        use BundleType::*;
        assert!(portable_from(true, false, None, false, true));
        assert!(!portable_from(true, false, Some(Nsis), false, true));
        assert!(!portable_from(true, false, Some(Msi), false, true));
        assert!(!portable_from(false, false, None, false, true));
        assert!(!portable_from(true, true, None, false, true));
        assert!(portable_from(true, true, None, true, true));
    }

    #[test]
    fn a_build_with_another_identity_is_never_portable() {
        // The private "DBine Test" build (io.addlayer.dbine.test, unbundled)
        // must not replace itself with production DBine.
        assert!(!portable_from(true, false, None, false, false));
        assert!(!portable_from(true, true, None, true, false));
    }

    #[test]
    fn a_rename_refused_for_a_moment_is_retried() {
        let mut calls = 0;
        let r = retrying(5, std::time::Duration::ZERO, || {
            calls += 1;
            if calls < 3 {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                Ok(())
            }
        });
        assert!(r.is_ok());
        assert_eq!(calls, 3);
    }

    #[test]
    fn a_rename_refused_every_time_gives_up() {
        let mut calls = 0;
        let r: std::io::Result<()> = retrying(4, std::time::Duration::ZERO, || {
            calls += 1;
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        assert!(r.is_err());
        assert_eq!(calls, 4);
    }

    #[test]
    fn a_failed_swap_is_remembered_for_its_version_only() {
        let s = Scratch::new("failedswap");
        let dir = s.0.join("data");
        assert!(!swap_failed_for(&dir, "2.0.0"));
        record_failed_swap(&dir, "2.0.0");
        assert!(swap_failed_for(&dir, "2.0.0"));
        assert!(!swap_failed_for(&dir, "2.0.1"));
    }

    #[test]
    fn replaces_the_exe_and_keeps_the_old_one_aside() {
        let s = Scratch::new("replace");
        let exe = s.exe("DBine_x64-portable.exe", "v1");
        replace_self(&exe, b"v2").unwrap();
        assert_eq!(read(&exe), "v2");
        assert_eq!(read(&sibling(&exe, ".old")), "v1");
        assert!(!sibling(&exe, ".new").exists());
    }

    #[test]
    fn uses_the_running_exe_name_even_when_renamed() {
        let s = Scratch::new("renamed");
        let exe = s.exe("DBine_x64-portable (1).exe", "v1");
        replace_self(&exe, b"v2").unwrap();
        assert_eq!(read(&exe), "v2");
        assert_eq!(read(&s.0.join("DBine_x64-portable (1).exe.old")), "v1");
        assert!(!s.0.join("DBine_x64-portable.exe").exists());
    }

    #[test]
    fn a_stale_old_copy_does_not_block_the_replace() {
        let s = Scratch::new("stale");
        let exe = s.exe("dbine.exe", "v1");
        s.exe("dbine.exe.old", "v0");
        replace_self(&exe, b"v2").unwrap();
        assert_eq!(read(&exe), "v2");
        assert_eq!(read(&sibling(&exe, ".old")), "v1");
    }

    #[test]
    fn a_failed_write_leaves_the_exe_untouched() {
        let s = Scratch::new("failed");
        let exe = s.exe("dbine.exe", "v1");
        // A folder where the new file would go: writing it fails.
        fs::create_dir(sibling(&exe, ".new")).unwrap();
        assert!(replace_self(&exe, b"v2").is_err());
        assert_eq!(read(&exe), "v1");
        assert!(!sibling(&exe, ".old").exists());
    }

    #[test]
    fn cleanup_removes_only_the_old_copy() {
        let s = Scratch::new("cleanup");
        let exe = s.exe("dbine.exe", "v2");
        s.exe("dbine.exe.old", "v1");
        cleanup_old(&exe);
        assert_eq!(read(&exe), "v2");
        assert!(!sibling(&exe, ".old").exists());
        // Nothing to remove: no error, nothing touched.
        cleanup_old(&exe);
        assert_eq!(read(&exe), "v2");
    }

    #[test]
    fn an_unwritable_folder_is_detected() {
        let s = Scratch::new("writable");
        assert!(folder_writable(&s.0));
        assert_eq!(
            fs::read_dir(&s.0).unwrap().count(),
            0,
            "the probe file is removed"
        );
        assert!(!folder_writable(&s.0.join("missing")));
    }
}
