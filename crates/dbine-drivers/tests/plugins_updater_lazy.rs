//! The app's start registers the drivers updater's change hook and builds
//! the updater on a background thread (src-tauri `start_updater`): the hook
//! alone must not build it, since building it verifies and reads the whole
//! cached drivers index. Its own test binary: nothing else builds it first.
//!
//! `cargo test -p dbine-drivers --no-default-features --features plugins --test plugins_updater_lazy`
#![cfg(feature = "plugins")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

#[test]
fn the_change_hook_does_not_build_the_updater() {
    // The updater's files go in a throwaway folder.
    let dir = std::env::temp_dir().join(format!("dbine-updater-lazy-{}", std::process::id()));
    dbine_driver::runtime::set_components_dir(dir.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    dbine_drivers::plugins::on_change(move || {
        seen.fetch_add(1, Ordering::SeqCst);
    });
    assert!(!dbine_drivers::plugins::ready());
    // Built later (the background thread, or the first caller), it calls
    // the hook registered before.
    std::thread::spawn(|| {
        dbine_drivers::plugins::updater();
    })
    .join()
    .unwrap();
    assert!(dbine_drivers::plugins::ready());
    let _ = dbine_drivers::plugins::remove("postgres");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let _ = std::fs::remove_dir_all(dir);
}
