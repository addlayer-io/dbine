//! The drivers folder set in Settings: with it, a driver's host is taken
//! from there and nothing is downloaded. (Its own test binary: the folder is
//! process-wide, and `DBINE_DRIVERS_DIR` must not be set.)

use dbine_plugin::install::{drivers_dir, ensure, exe_name, set_drivers_dir, Catalog, HostAsset};

#[tokio::test]
async fn hosts_come_from_the_folder_set_in_settings() {
    std::env::remove_var("DBINE_DRIVERS_DIR");
    let mut catalog = Catalog {
        target: "x86_64-unknown-linux-gnu".into(),
        // Nothing listens there: a download would fail.
        base_url: "http://127.0.0.1:9/drivers".into(),
        ..Default::default()
    };
    catalog.hosts.insert(
        "postgres".into(),
        HostAsset {
            version: "1.2.3".into(),
            file: "postgres.gz".into(),
            size: 1,
            sha256: "00".into(),
        },
    );
    let dir = tempfile::tempdir().unwrap();

    set_drivers_dir(Some(dir.path().to_path_buf()));
    assert_eq!(drivers_dir().as_deref(), Some(dir.path()));

    // Not there: the error names the folder, and nothing is downloaded.
    let err = ensure(&catalog, "postgres", "PostgreSQL", vec![])
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("PostgreSQL") && err.contains("carpeta de drivers"),
        "{err}"
    );

    // There: that file.
    let exe = dir.path().join(exe_name("postgres", "1.2.3"));
    std::fs::write(&exe, b"host").unwrap();
    let got = ensure(&catalog, "postgres", "PostgreSQL", vec![])
        .await
        .unwrap();
    assert_eq!(got, exe);

    // Cleared: back to downloading (and the download fails here).
    set_drivers_dir(None);
    assert_eq!(drivers_dir(), None);
    assert!(ensure(&catalog, "postgres", "PostgreSQL", vec![])
        .await
        .is_err());
}
