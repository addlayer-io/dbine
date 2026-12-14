//! The UI's backend-message catalogs, which the binary carries once (packed
//! by build.rs) for both the UI and the tasks (crate::tasks::i18n).

#[derive(serde::Deserialize)]
pub struct BackendCatalogArgs {
    /// A UI language code (`en`, `pt`…).
    pub lang: String,
}

/// `web/src/locales/<lang>/backend.json` as a JSON object (message →
/// translation), or `null` for Spanish (the source) and unknown languages.
/// Sent as the JSON text it already is, without building a map first.
#[tauri::command(rename_all = "camelCase")]
pub async fn backend_catalog(args: BackendCatalogArgs) -> tauri::ipc::Response {
    tauri::ipc::Response::new(
        crate::tasks::i18n::catalog_json(&args.lang).unwrap_or_else(|| "null".to_string()),
    )
}
