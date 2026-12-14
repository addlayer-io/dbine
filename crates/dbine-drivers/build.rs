//! With the `plugins` feature, the catalog of downloadable drivers (what
//! each says about itself and where its host is published) is built into
//! the registry: `DBINE_PLUGIN_CATALOG` points to it (the release workflow
//! writes it; see scripts/build-driver-hosts.py). Without it the build has
//! only its built-in drivers.
//!
//! The catalog goes into the binary zstd-compressed (level 19): 1.5 MB of
//! JSON takes about 0.1 MB, and src/lib.rs decodes it once, on first use,
//! in about a millisecond. `plugins.json` stays next to it for the test that
//! checks the decoded text is the source.

fn main() {
    println!("cargo:rerun-if-env-changed=DBINE_PLUGIN_CATALOG");
    #[cfg(feature = "plugins")]
    catalog();
}

#[cfg(feature = "plugins")]
fn catalog() {
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let text: Vec<u8> = match std::env::var("DBINE_PLUGIN_CATALOG") {
        Ok(path) if !path.is_empty() => {
            println!("cargo:rerun-if-changed={path}");
            std::fs::read(&path).unwrap_or_else(|e| panic!("DBINE_PLUGIN_CATALOG ({path}): {e}"))
        }
        _ => {
            println!("cargo:warning=feature `plugins` sin DBINE_PLUGIN_CATALOG: la app no va a ofrecer drivers descargables");
            br#"{"target":"","base_url":"","hosts":{},"drivers":[]}"#.to_vec()
        }
    };
    let packed = zstd::bulk::compress(&text, 19).expect("compressing the driver catalog");
    std::fs::write(out_dir.join("plugins.json.zst"), packed).unwrap();
    std::fs::write(out_dir.join("plugins.json"), text).unwrap();
}
