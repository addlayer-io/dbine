//! The portable Windows exe (`DBine_x64-portable.exe`, docs/distribution.md):
//! the release's `dbine.exe` shipped on its own, with no installer around
//! it. It keeps the same data folders as the installed app and updates
//! itself by swapping its own file (commands/updates.rs), never by running
//! the NSIS setup, which would leave an installed copy behind.
//!
//! Only Windows calls it; the tests run everywhere.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};

use tauri::utils::config::BundleType;

/// This process is the portable exe: a Windows release build that no
/// installer patched (the release resets the bundle type of the portable
/// copy, scripts/portable_exe.py). Debug builds count only with
/// `DBINE_PORTABLE=1`, to try the self-update on Windows.
pub fn is_portable() -> bool {
    portable_from(
        cfg!(windows),
        cfg!(debug_assertions),
        tauri::utils::platform::bundle_type(),
        forced(),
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
) -> bool {
    windows && bundle.is_none() && (!debug || forced)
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

/// Puts `bytes` (the new, already verified exe) in place of `exe`, the
/// running one, which Windows lets a process rename but not overwrite. The
/// running copy is kept as `<exe>.old` until the next start removes it. If
/// any step fails, `exe` is left as it was.
pub fn replace_self(exe: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let new = sibling(exe, ".new");
    let old = sibling(exe, ".old");
    if let Err(e) = std::fs::write(&new, bytes) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(exe, &old) {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&new, exe) {
        // Put the running copy back where it was.
        let _ = std::fs::rename(&old, exe);
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    Ok(())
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
        assert!(portable_from(true, false, None, false));
        assert!(!portable_from(true, false, Some(Nsis), false));
        assert!(!portable_from(true, false, Some(Msi), false));
        assert!(!portable_from(false, false, None, false));
        assert!(!portable_from(true, true, None, false));
        assert!(portable_from(true, true, None, true));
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
