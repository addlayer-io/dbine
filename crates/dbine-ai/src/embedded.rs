//! The model built into DBine: a small code model run by llama.cpp, both
//! downloaded once into the app's data folder. Nothing to install and
//! nothing leaves the machine.
//!
//! llama.cpp is not built into the app. Its official build for the platform
//! (pinned release, SHA-256) comes down with the first model, or with the
//! first chat when a model is already on disk; its `llama-server` runs as a
//! child process on 127.0.0.1 with a random API key, and chats go through
//! its OpenAI-compatible API. Whoever never uses the built-in model
//! downloads nothing.
//!
//! `DBINE_LLAMA_DIR` points to a llama.cpp already on disk (a folder with
//! `llama-server`) and nothing is downloaded: the Flathub build ships it
//! inside the app (flatpak/, docs/flathub.md).

use crate::{AiError, Cancel, ChatRequest, OnDelta, Result};
use futures::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// A model DBine can download and run.
#[derive(Debug, Clone, Serialize)]
pub struct CatalogModel {
    pub id: &'static str,
    pub label: &'static str,
    pub detail: &'static str,
    pub file: &'static str,
    pub url: &'static str,
    pub size: u64,
    pub sha256: &'static str,
    /// RAM it's comfortable with (GB).
    pub min_ram_gb: u32,
}

/// Qwen2.5-Coder Instruct, Q4_K_M, from Qwen's own repositories (sizes and
/// SHA-256 as Hugging Face reports them).
pub const CATALOG: &[CatalogModel] = &[
    CatalogModel {
        id: "qwen2.5-coder-3b",
        label: "Qwen2.5-Coder 3B",
        detail: "rápido y liviano · 2,1 GB",
        file: "qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/main/qwen2.5-coder-3b-instruct-q4_k_m.gguf",
        size: 2_104_932_800,
        sha256: "724fb256bec1ff062b2f65e4569e871ad2e95ab2a3989723d1769c54294730b7",
        min_ram_gb: 8,
    },
    CatalogModel {
        id: "qwen2.5-coder-7b",
        label: "Qwen2.5-Coder 7B",
        detail: "mejores respuestas en SQL · 4,7 GB",
        file: "qwen2.5-coder-7b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-7B-Instruct-GGUF/resolve/main/qwen2.5-coder-7b-instruct-q4_k_m.gguf",
        size: 4_683_073_536,
        sha256: "509287f78cb4d4cf6b3843734733b914b2c158e43e22a7f4bf5e963800894d3c",
        min_ram_gb: 16,
    },
    // The smallest that gets cross-database SQL Server right (brackets,
    // three-part names): 3B, 7B and 14B didn't in the refusal/quality bench
    // of 2026-10-03, and Qwen3-30B-A3B ran out of tokens thinking.
    CatalogModel {
        id: "qwen2.5-coder-32b",
        label: "Qwen2.5-Coder 32B",
        detail: "el más preciso en SQL · 19,9 GB",
        file: "qwen2.5-coder-32b-instruct-q4_k_m.gguf",
        url: "https://huggingface.co/Qwen/Qwen2.5-Coder-32B-Instruct-GGUF/resolve/main/qwen2.5-coder-32b-instruct-q4_k_m.gguf",
        size: 19_851_335_872,
        sha256: "4d64b316b5e6319d9613e0d97935d9ebd631fc7e334da400d00085eca749d085",
        min_ram_gb: 48,
    },
];

/// Embedding models, for the vector search's text → vector: the weights
/// Ollama serves under the same names (f16 nomic from Nomic's own
/// repository; bge-m3 in Q8_0 from ggml-org, llama.cpp's own), so vectors
/// made there are found here. Run by a second `llama-server`, so a search
/// doesn't unload the chat's model.
pub const EMBED_CATALOG: &[CatalogModel] = &[
    CatalogModel {
        id: "nomic-embed-text-v1.5",
        label: "nomic-embed-text v1.5",
        detail: "768 dimensiones · el más usado · 274 MB",
        file: "nomic-embed-text-v1.5.f16.gguf",
        url: "https://huggingface.co/nomic-ai/nomic-embed-text-v1.5-GGUF/resolve/main/nomic-embed-text-v1.5.f16.gguf",
        size: 274_290_560,
        sha256: "f7af6f66802f4df86eda10fe9bbcfc75c39562bed48ef6ace719a251cf1c2fdb",
        min_ram_gb: 4,
    },
    CatalogModel {
        id: "bge-m3",
        label: "bge-m3",
        detail: "1024 dimensiones · multilingüe · 635 MB",
        file: "bge-m3-q8_0.gguf",
        url: "https://huggingface.co/ggml-org/bge-m3-Q8_0-GGUF/resolve/main/bge-m3-q8_0.gguf",
        size: 634_553_760,
        sha256: "aa473d51f451a22f0fcf39ba3330c14bed38a385712b1113440f69df4047a173",
        min_ram_gb: 4,
    },
];

/// A chat or embedding model of the catalogs.
pub fn catalog_model(id: &str) -> Option<&'static CatalogModel> {
    CATALOG.iter().chain(EMBED_CATALOG).find(|m| m.id == id)
}

// -- engine (llama.cpp) -------------------------------------------------------------

/// The llama.cpp release the engine comes from.
const ENGINE_TAG: &str = "b11213";

/// llama.cpp's official build for this platform (github.com/ggml-org/
/// llama.cpp/releases; sizes and SHA-256 as the release lists them). CPU on
/// Windows and Linux, Metal on macOS, as before.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ENGINE: Option<CatalogModel> = Some(engine(
    "llama-b11213-bin-macos-arm64.tar.gz",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11213/llama-b11213-bin-macos-arm64.tar.gz",
    11_755_479,
    "ab4774bfbfdf55fa62e1b5190c6468a571e3eb266f23b9e07b8ac9235022a025",
));
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
const ENGINE: Option<CatalogModel> = Some(engine(
    "llama-b11213-bin-macos-x64.tar.gz",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11213/llama-b11213-bin-macos-x64.tar.gz",
    11_309_055,
    "03cd4c9fd9f0afe6dc5a68383a5002739c34ebb8a3d1d20a11804137d6906466",
));
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
const ENGINE: Option<CatalogModel> = Some(engine(
    "llama-b11213-bin-win-cpu-x64.zip",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11213/llama-b11213-bin-win-cpu-x64.zip",
    19_154_670,
    "2e2c98edd541ed420b504c54fb6271d113bd2edbf20e388e59957f85d2af4df2",
));
#[cfg(all(target_os = "windows", target_arch = "aarch64"))]
const ENGINE: Option<CatalogModel> = Some(engine(
    "llama-b11213-bin-win-cpu-arm64.zip",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11213/llama-b11213-bin-win-cpu-arm64.zip",
    12_040_642,
    "8772df4b4d1af6e2367c604b9670fd5f5afea61d4fbe30f6ee3e96a58e7e3c1b",
));
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
const ENGINE: Option<CatalogModel> = Some(engine(
    "llama-b11213-bin-ubuntu-x64.tar.gz",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11213/llama-b11213-bin-ubuntu-x64.tar.gz",
    17_403_410,
    "f7a999e8946974f33c803b053b1aab9633605f4d1460839a711e863624ccd2e2",
));
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
const ENGINE: Option<CatalogModel> = Some(engine(
    "llama-b11213-bin-ubuntu-arm64.tar.gz",
    "https://github.com/ggml-org/llama.cpp/releases/download/b11213/llama-b11213-bin-ubuntu-arm64.tar.gz",
    13_499_607,
    "980073eb27c3a9525bd529c0f03521b4155fdc56f901a4e4efe9982b6a9eebde",
));
#[cfg(not(any(all(
    any(target_os = "macos", target_os = "windows", target_os = "linux"),
    any(target_arch = "x86_64", target_arch = "aarch64")
),)))]
const ENGINE: Option<CatalogModel> = None;

#[allow(dead_code)]
const fn engine(
    file: &'static str,
    url: &'static str,
    size: u64,
    sha256: &'static str,
) -> CatalogModel {
    CatalogModel {
        id: "llama.cpp",
        label: "el motor de IA",
        detail: "",
        file,
        url,
        size,
        sha256,
        min_ram_gb: 0,
    }
}

/// Whether the built-in model can run on this platform.
pub const ENABLED: bool = ENGINE.is_some();

const SERVER_EXE: &str = if cfg!(windows) {
    "llama-server.exe"
} else {
    "llama-server"
};

fn engine_dir(dir: &Path) -> PathBuf {
    bundled_engine().unwrap_or_else(|| dir.join(format!("llama.cpp-{ENGINE_TAG}")))
}

/// The llama.cpp that came with the app (`DBINE_LLAMA_DIR`), if any.
fn bundled_engine() -> Option<PathBuf> {
    std::env::var_os("DBINE_LLAMA_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

pub fn engine_installed(dir: &Path) -> bool {
    engine_dir(dir).join(SERVER_EXE).is_file()
}

/// Bytes the engine still has to download (0 once installed).
pub fn engine_pending(dir: &Path) -> u64 {
    if engine_installed(dir) {
        0
    } else {
        ENGINE.as_ref().map_or(0, |e| e.size)
    }
}

/// Download and unpack the engine unless it's there. `progress(done, total)`
/// over the archive's bytes.
pub async fn ensure_engine(
    dir: &Path,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    cancel: &Cancel,
) -> Result<()> {
    let e = ENGINE.as_ref().ok_or_else(|| {
        AiError::NotAvailable("el modelo integrado no está disponible en esta plataforma".into())
    })?;
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = INSTALL.lock().await;
    if engine_installed(dir) {
        return Ok(());
    }
    if let Some(b) = bundled_engine() {
        return Err(AiError::NotAvailable(format!(
            "falta el motor de IA que viene con DBine ({})",
            b.join(SERVER_EXE).display()
        )));
    }
    let archive = download_from(dir, e, e.url, progress, cancel).await?;
    let dest = engine_dir(dir);
    let a = archive.clone();
    tokio::task::spawn_blocking(move || unpack(&a, &dest))
        .await
        .map_err(|e| AiError::Provider(e.to_string()))?
        .map_err(|e| AiError::Provider(format!("no se pudo instalar el motor de IA: {e}")))?;
    let _ = tokio::fs::remove_file(&archive).await;
    Ok(())
}

/// Unpack the release archive (tar.gz or zip) into `dest`, without its top
/// `llama-<tag>/` folder. Unpacked aside and renamed, so a half-unpacked
/// engine is never taken for an installed one.
fn unpack(archive: &Path, dest: &Path) -> std::io::Result<()> {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = dest.with_file_name(format!("{name}.tmp"));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    let file = std::fs::File::open(archive)?;
    if archive.extension().is_some_and(|x| x == "zip") {
        let mut zip = zip::ZipArchive::new(file).map_err(std::io::Error::other)?;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(std::io::Error::other)?;
            let Some(rel) = entry.enclosed_name().and_then(|p| inner_path(&p)) else {
                continue;
            };
            let out = tmp.join(rel);
            if entry.is_dir() {
                std::fs::create_dir_all(&out)?;
                continue;
            }
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::io::copy(&mut entry, &mut std::fs::File::create(&out)?)?;
            #[cfg(unix)]
            if let Some(mode) = entry.unix_mode() {
                use std::os::unix::fs::PermissionsExt;
                // Only the rwx bits: never setuid, setgid or sticky from an archive.
                std::fs::set_permissions(&out, std::fs::Permissions::from_mode(mode & 0o777))?;
            }
        }
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
        for entry in tar.entries()? {
            let mut entry = entry?;
            let Some(rel) = inner_path(&entry.path()?) else {
                continue;
            };
            let out = tmp.join(rel);
            if let Some(p) = out.parent() {
                std::fs::create_dir_all(p)?;
            }
            // Keeps the executable bits and the libraries' symlinks.
            entry.unpack(&out)?;
        }
    }
    if !tmp.join(SERVER_EXE).is_file() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(std::io::Error::other(format!(
            "el archivo no trae {SERVER_EXE}"
        )));
    }
    let _ = std::fs::remove_dir_all(dest);
    std::fs::rename(&tmp, dest)
}

/// A path inside the archive without the top `llama-<tag>/` folder; `None`
/// for that folder itself and for anything that isn't a plain relative path.
fn inner_path(p: &Path) -> Option<PathBuf> {
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => parts.push(s),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts
        .first()
        .is_some_and(|f| *f == format!("llama-{ENGINE_TAG}").as_str())
    {
        parts.remove(0);
    }
    (!parts.is_empty()).then(|| parts.iter().collect())
}

// -- models -------------------------------------------------------------------------

pub fn model_path(dir: &Path, m: &CatalogModel) -> PathBuf {
    dir.join(m.file)
}

/// Downloaded chat models (complete files only).
pub fn installed(dir: &Path) -> Vec<&'static CatalogModel> {
    complete(dir, CATALOG)
}

/// Downloaded embedding models (complete files only).
pub fn installed_embed(dir: &Path) -> Vec<&'static CatalogModel> {
    complete(dir, EMBED_CATALOG)
}

fn complete(dir: &Path, list: &'static [CatalogModel]) -> Vec<&'static CatalogModel> {
    list.iter()
        .filter(|m| {
            std::fs::metadata(model_path(dir, m))
                .map(|md| md.len() == m.size)
                .unwrap_or(false)
        })
        .collect()
}

/// Download a model into `dir`, resuming a partial download, and check its
/// SHA-256 before putting it in place. `progress(done, total)`.
pub async fn download(
    dir: &Path,
    m: &CatalogModel,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    cancel: &Cancel,
) -> Result<PathBuf> {
    download_from(dir, m, m.url, progress, cancel).await
}

pub async fn download_from(
    dir: &Path,
    m: &CatalogModel,
    url: &str,
    progress: &(dyn Fn(u64, u64) + Send + Sync),
    cancel: &Cancel,
) -> Result<PathBuf> {
    let io = |e: std::io::Error| AiError::Provider(format!("no se pudo guardar {}: {e}", m.label));
    tokio::fs::create_dir_all(dir).await.map_err(io)?;
    let dest = model_path(dir, m);
    if std::fs::metadata(&dest)
        .map(|md| md.len() == m.size)
        .unwrap_or(false)
    {
        return Ok(dest);
    }
    let part = dir.join(format!("{}.part", m.file));
    let mut have = tokio::fs::metadata(&part)
        .await
        .map(|md| md.len())
        .unwrap_or(0);
    if have > m.size {
        let _ = tokio::fs::remove_file(&part).await;
        have = 0;
    }
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    let mut req = client.get(url);
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let resp = req
        .send()
        .await
        .map_err(|e| AiError::Provider(format!("no se pudo descargar {}: {e}", m.label)))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(AiError::Provider(format!(
            "no se pudo descargar {}: HTTP {}",
            m.label,
            status.as_u16()
        )));
    }
    // The server may ignore the range: start over then.
    if have > 0 && status != reqwest::StatusCode::PARTIAL_CONTENT {
        have = 0;
    }
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(have > 0)
        .truncate(have == 0)
        .open(&part)
        .await
        .map_err(io)?;
    let mut done = have;
    progress(done, m.size);
    let mut stream = resp.bytes_stream();
    let mut last = std::time::Instant::now();
    loop {
        let chunk = tokio::select! {
            c = stream.next() => c,
            _ = cancel.cancelled() => {
                file.flush().await.map_err(io)?;
                return Err(AiError::Cancelled);
            }
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.map_err(|e| {
            AiError::Provider(format!(
                "se cortó la descarga (se retoma al reintentar): {e}"
            ))
        })?;
        file.write_all(&chunk).await.map_err(io)?;
        done += chunk.len() as u64;
        if last.elapsed().as_millis() > 200 {
            progress(done, m.size);
            last = std::time::Instant::now();
        }
    }
    file.flush().await.map_err(io)?;
    drop(file);
    progress(done, m.size);
    if done != m.size {
        return Err(AiError::Provider(format!(
            "la descarga quedó incompleta ({done} de {} bytes): reintentá para retomarla",
            m.size
        )));
    }
    // Check the whole file (off the async threads: GBs of hashing).
    let p = part.clone();
    let sum = tokio::task::spawn_blocking(move || -> std::io::Result<String> {
        let mut f = std::fs::File::open(p)?;
        let mut h = Sha256::new();
        std::io::copy(&mut f, &mut h)?;
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    })
    .await
    .map_err(|e| AiError::Provider(e.to_string()))?
    .map_err(io)?;
    if sum != m.sha256 {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(AiError::Provider(format!(
            "{} descargado no coincide con el original (SHA-256): se borró, reintentá",
            m.label
        )));
    }
    tokio::fs::rename(&part, &dest).await.map_err(io)?;
    Ok(dest)
}

pub fn delete(dir: &Path, m: &CatalogModel) -> Result<()> {
    server::stop_if(&model_path(dir, m));
    for p in [model_path(dir, m), dir.join(format!("{}.part", m.file))] {
        match std::fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(AiError::Provider(format!(
                    "no se pudo borrar el modelo: {e}"
                )))
            }
        }
    }
    Ok(())
}

/// Stop the engine. Call it before the process exits, so no `llama-server`
/// outlives the app.
pub fn shutdown() {
    server::stop();
}

// -- chat ---------------------------------------------------------------------------

/// Longest answer, in tokens.
const MAX_NEW_TOKENS: u32 = 3072;

/// Run a chat on a downloaded model (the engine must be installed:
/// `ensure_engine`).
pub async fn chat(
    dir: &Path,
    req: &ChatRequest,
    on_delta: OnDelta<'_>,
    cancel: &Cancel,
) -> Result<String> {
    let id = req.model.clone().unwrap_or_default();
    let m = catalog_model(&id)
        .ok_or_else(|| AiError::NotAvailable("elegí un modelo integrado".into()))?;
    if !installed(dir).iter().any(|x| x.id == m.id) {
        return Err(AiError::NotAvailable(format!(
            "el modelo {} no está descargado",
            m.label
        )));
    }
    if !engine_installed(dir) {
        return Err(AiError::NotAvailable(
            "falta el motor de IA: volvé a intentar para descargarlo".into(),
        ));
    }
    let (base, key) = server::ready(
        server::Slot::Chat,
        &engine_dir(dir),
        &model_path(dir, m),
        cancel,
    )
    .await?;
    // Low temperature: SQL wants the likely answer, not a creative one.
    let body = serde_json::json!({
        "messages": crate::openai::messages(req),
        "stream": true,
        "temperature": 0.2,
        "top_p": 0.95,
        "min_p": 0.05,
        "max_tokens": MAX_NEW_TOKENS,
        "seed": 42,
    });
    let request = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(key)
        .json(&body);
    match crate::openai::stream(request, "El modelo integrado", "el modelo integrado no responde".into(), on_delta).await {
        Err(AiError::Provider(msg)) if msg.contains("exceed") => Err(AiError::Provider(
            "la pregunta con la estructura de la base no entra en el modelo: desactivá «Incluir estructura» o usá un modelo más grande".into(),
        )),
        r => r,
    }
}

// -- embeddings ---------------------------------------------------------------------

/// The vector of `text` with a downloaded embedding model (the engine must be
/// installed: `ensure_engine`). llama.cpp's OpenAI endpoint gives it
/// normalized, as Ollama does.
pub async fn embed(dir: &Path, model: &str, text: &str, cancel: &Cancel) -> Result<Vec<f64>> {
    let m = EMBED_CATALOG
        .iter()
        .find(|m| m.id == model)
        .ok_or_else(|| AiError::NotAvailable("elegí un modelo de embeddings integrado".into()))?;
    if !installed_embed(dir).iter().any(|x| x.id == m.id) {
        return Err(AiError::NotAvailable(format!(
            "el modelo {} no está descargado",
            m.label
        )));
    }
    if !engine_installed(dir) {
        return Err(AiError::NotAvailable(
            "falta el motor de IA: volvé a intentar para descargarlo".into(),
        ));
    }
    let (base, key) = server::ready(
        server::Slot::Embed,
        &engine_dir(dir),
        &model_path(dir, m),
        cancel,
    )
    .await?;
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/embeddings"))
        .bearer_auth(key)
        .json(&serde_json::json!({ "model": m.id, "input": text }))
        .send()
        .await
        .map_err(|e| AiError::Provider(format!("el modelo integrado no responde ({e})")))?;
    let status = resp.status().as_u16();
    let body: serde_json::Value = resp.json().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        let msg = body
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        return Err(AiError::Provider(format!(
            "el modelo integrado: {msg} (HTTP {status})"
        )));
    }
    body.pointer("/data/0/embedding")
        .and_then(serde_json::Value::as_array)
        .filter(|a| !a.is_empty())
        .and_then(|a| {
            a.iter()
                .map(|x| x.as_f64().filter(|f| f.is_finite()))
                .collect::<Option<Vec<f64>>>()
        })
        .ok_or_else(|| {
            AiError::Provider("el modelo integrado: la respuesta no trae un vector".into())
        })
}

/// The running `llama-server`s: one for chats, with the model of the last
/// chat loaded (loading takes a few seconds, so it stays up between
/// answers), and one for embeddings, so a search doesn't unload the chat's
/// model.
mod server {
    use super::SERVER_EXE;
    use crate::{AiError, Cancel, Result};
    use std::collections::VecDeque;
    use std::io::BufRead;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Context window (tokens): a question with the database structure
    /// fits with room for the answer.
    const CONTEXT: &str = "16384";

    /// Embedding models read their whole input in one batch: the longest
    /// input any catalog model takes (bge-m3: 8192 tokens).
    const EMBED_CONTEXT: &str = "8192";

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Slot {
        Chat,
        Embed,
    }

    impl Slot {
        fn index(self) -> usize {
            self as usize
        }
        fn pid_file(self) -> &'static str {
            match self {
                Slot::Chat => "server.pid",
                Slot::Embed => "embed-server.pid",
            }
        }
        fn args(self) -> &'static [&'static str] {
            match self {
                // Every layer on the GPU (Metal) when there is one; one chat at a time.
                Slot::Chat => &[
                    "--n-gpu-layers",
                    "999",
                    "--ctx-size",
                    CONTEXT,
                    "--parallel",
                    "1",
                    "--no-webui",
                    "--offline",
                ],
                // One request at a time, the whole input in one batch.
                Slot::Embed => &[
                    "--embeddings",
                    "--n-gpu-layers",
                    "999",
                    "--ctx-size",
                    EMBED_CONTEXT,
                    "--batch-size",
                    EMBED_CONTEXT,
                    "--ubatch-size",
                    EMBED_CONTEXT,
                    "--parallel",
                    "1",
                    "--no-webui",
                    "--offline",
                ],
            }
        }
    }

    struct Running {
        child: Child,
        engine: PathBuf,
        model: PathBuf,
        base: String,
        key: String,
        /// The server's last log lines, to explain a failed start.
        log: Arc<Mutex<VecDeque<String>>>,
    }

    static RUNNING: [Mutex<Option<Running>>; 2] = [Mutex::new(None), Mutex::new(None)];
    static STARTING: [tokio::sync::Mutex<()>; 2] = [
        tokio::sync::Mutex::const_new(()),
        tokio::sync::Mutex::const_new(()),
    ];

    /// Stop both servers.
    pub fn stop() {
        stop_slot(Slot::Chat);
        stop_slot(Slot::Embed);
    }

    fn stop_slot(slot: Slot) {
        let taken = RUNNING[slot.index()].lock().ok().and_then(|mut r| r.take());
        if let Some(mut s) = taken {
            let _ = s.child.kill();
            let _ = s.child.wait();
            let _ = std::fs::remove_file(s.engine.join(slot.pid_file()));
        }
    }

    /// Stop the server that has `model` loaded, if one has.
    pub fn stop_if(model: &Path) {
        for slot in [Slot::Chat, Slot::Embed] {
            let running = RUNNING[slot.index()]
                .lock()
                .ok()
                .is_some_and(|r| r.as_ref().is_some_and(|s| s.model == model));
            if running {
                stop_slot(slot);
            }
        }
    }

    /// The server's address and key, with `model` loaded; starts it (or
    /// restarts it with another model) when needed.
    pub async fn ready(
        slot: Slot,
        engine: &Path,
        model: &Path,
        cancel: &Cancel,
    ) -> Result<(String, String)> {
        let _guard = STARTING[slot.index()].lock().await;
        if let Ok(mut r) = RUNNING[slot.index()].lock() {
            if let Some(s) = r.as_mut() {
                if s.model == model && matches!(s.child.try_wait(), Ok(None)) {
                    return Ok((s.base.clone(), s.key.clone()));
                }
            }
        }
        stop_slot(slot);
        kill_stale(engine, slot);
        let fail = |e: std::io::Error| {
            AiError::Provider(format!("no se pudo iniciar el motor de IA: {e}"))
        };
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map_err(fail)?
            .port();
        let key = random_key();
        let mut cmd = Command::new(engine.join(SERVER_EXE));
        cmd.current_dir(engine)
            .arg("--model")
            .arg(model)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--api-key",
                &key,
            ])
            .args(slot.args())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: no console window next to the app.
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.spawn().map_err(fail)?;
        let _ = std::fs::write(engine.join(slot.pid_file()), child.id().to_string());
        let log = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(err) = child.stderr.take() {
            let log = log.clone();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(err)
                    .lines()
                    .map_while(std::result::Result::ok)
                {
                    tracing::trace!(target: "llama", "{line}");
                    if let Ok(mut l) = log.lock() {
                        if l.len() == 40 {
                            l.pop_front();
                        }
                        l.push_back(line);
                    }
                }
            });
        }
        let base = format!("http://127.0.0.1:{port}");
        if let Ok(mut r) = RUNNING[slot.index()].lock() {
            *r = Some(Running {
                child,
                engine: engine.to_path_buf(),
                model: model.to_path_buf(),
                base: base.clone(),
                key: key.clone(),
                log,
            });
        }
        if let Err(e) = wait_ready(slot, &base, cancel).await {
            stop_slot(slot);
            return Err(e);
        }
        Ok((base, key))
    }

    /// Wait for `/health` (the model loads first); fails if the server exits.
    async fn wait_ready(slot: Slot, base: &str, cancel: &Cancel) -> Result<()> {
        let client = reqwest::Client::new();
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            if cancel.is_cancelled() {
                return Err(AiError::Cancelled);
            }
            if let Some(e) = exited(slot) {
                return Err(e);
            }
            if let Ok(r) = client
                .get(format!("{base}/health"))
                .timeout(Duration::from_secs(2))
                .send()
                .await
            {
                if r.status().is_success() {
                    return Ok(());
                }
            }
            if Instant::now() > deadline {
                return Err(AiError::Provider(
                    "el motor de IA no terminó de cargar el modelo en 3 minutos".into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Why the server stopped, if it did.
    fn exited(slot: Slot) -> Option<AiError> {
        let mut r = RUNNING[slot.index()].lock().ok()?;
        let s = r.as_mut()?;
        let status = s.child.try_wait().ok()??;
        // STATUS_DLL_NOT_FOUND: the Visual C++ runtime is missing.
        if cfg!(windows) && status.code() == Some(0xC000_0135_u32 as i32) {
            return Some(AiError::Provider(
                "al motor de IA le falta el runtime de Visual C++ de Microsoft: instalá «Microsoft Visual C++ Redistributable» y volvé a intentar".into(),
            ));
        }
        let tail: Vec<String> = s
            .log
            .lock()
            .map(|l| l.iter().rev().take(3).rev().cloned().collect())
            .unwrap_or_default();
        Some(AiError::Provider(format!(
            "el motor de IA se cerró al cargar el modelo ({status}): {}",
            tail.join(" · ")
        )))
    }

    /// A server left behind by a previous run that didn't close cleanly.
    fn kill_stale(engine: &Path, slot: Slot) {
        let file = engine.join(slot.pid_file());
        let Ok(pid) = std::fs::read_to_string(&file) else {
            return;
        };
        let _ = std::fs::remove_file(&file);
        let Ok(pid) = pid.trim().parse::<u32>() else {
            return;
        };
        let pid = pid.to_string();
        #[cfg(unix)]
        {
            let out = Command::new("ps")
                .args(["-p", &pid, "-o", "comm="])
                .output();
            if out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("llama-server")) {
                let _ = Command::new("kill").arg(&pid).status();
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let out = Command::new("tasklist")
                .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
                .creation_flags(0x0800_0000)
                .output();
            if out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("llama-server")) {
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid, "/F"])
                    .creation_flags(0x0800_0000)
                    .status();
            }
        }
    }

    /// 128 random bits (std's hasher keys come from the OS).
    fn random_key() -> String {
        use std::hash::{BuildHasher, Hasher};
        (0..2)
            .map(|_| {
                format!(
                    "{:016x}",
                    std::collections::hash_map::RandomState::new()
                        .build_hasher()
                        .finish()
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_consistent() {
        for m in CATALOG {
            assert!(m.url.ends_with(m.file));
            assert_eq!(m.sha256.len(), 64);
        }
        assert!(catalog_model("qwen2.5-coder-3b").is_some());
        for m in EMBED_CATALOG {
            assert!(m.url.ends_with(m.file));
            assert_eq!(m.sha256.len(), 64);
            assert!(catalog_model(m.id).is_some(), "downloadable by id");
            assert!(!CATALOG.iter().any(|c| c.id == m.id || c.file == m.file));
        }
        if let Some(e) = ENGINE {
            assert!(e.url.ends_with(e.file));
            assert!(e.url.contains(&format!("/download/{ENGINE_TAG}/")));
            assert_eq!(e.sha256.len(), 64);
        }
    }

    #[test]
    fn archive_paths_lose_the_top_folder() {
        let p = |s: &str| inner_path(Path::new(s));
        assert_eq!(
            p("llama-b11213/llama-server"),
            Some(PathBuf::from("llama-server"))
        );
        assert_eq!(p("llama-b11213/"), None);
        assert_eq!(
            p("llama-batched-bench-impl.dll"),
            Some(PathBuf::from("llama-batched-bench-impl.dll"))
        );
        assert_eq!(p("llama-b11213/../evil"), None);
        assert_eq!(p("/etc/passwd"), None);
    }

    /// Resumable download with SHA-256 check, against a local HTTP server
    /// that honours `Range` (a fake 1 KB "model").
    #[tokio::test]
    async fn downloads_resume_and_verify() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let content: Vec<u8> = (0..1024u32).map(|i| (i % 251) as u8).collect();
        let sha: String = Sha256::digest(&content)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let sha: &'static str = Box::leak(sha.into_boxed_str());
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let body = content.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap();
                    let req = String::from_utf8_lossy(&buf[..n]).to_lowercase();
                    let from: usize = req
                        .split("range: bytes=")
                        .nth(1)
                        .and_then(|r| r.split('-').next())
                        .and_then(|x| x.parse().ok())
                        .unwrap_or(0);
                    let part = &body[from..];
                    let status = if from > 0 {
                        "206 Partial Content"
                    } else {
                        "200 OK"
                    };
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        part.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(part).await;
                });
            }
        });
        let d = tempfile::tempdir().unwrap();
        let m = CatalogModel {
            id: "t",
            label: "t",
            detail: "",
            file: "t.gguf",
            url: "",
            size: 1024,
            sha256: sha,
            min_ram_gb: 0,
        };
        // A previous, interrupted download.
        std::fs::write(d.path().join("t.gguf.part"), &content[..300]).unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let p = download_from(
            d.path(),
            &m,
            &format!("http://{addr}/t.gguf"),
            &|a, _| seen.lock().unwrap().push(a),
            &Cancel::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), content);
        assert_eq!(
            seen.lock().unwrap()[0],
            300,
            "resumed from the partial file"
        );
        assert_eq!(installed(d.path()).len(), 0, "not in the catalog");

        // A corrupt download is refused and removed.
        let bad = CatalogModel {
            sha256: "00",
            file: "u.gguf",
            ..m
        };
        let e = download_from(
            d.path(),
            &bad,
            &format!("http://{addr}/u.gguf"),
            &|_, _| {},
            &Cancel::new(),
        )
        .await
        .unwrap_err();
        assert!(e.to_string().contains("SHA-256"));
        assert!(!d.path().join("u.gguf.part").exists());
    }

    /// A tar.gz release archive with these `(path, contents, mode)` entries.
    fn tar_gz(path: &Path, entries: &[(&str, &[u8], u32)]) {
        let gz = flate2::write::GzEncoder::new(
            std::fs::File::create(path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut b = tar::Builder::new(gz);
        for (name, data, mode) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(*mode);
            h.set_cksum();
            b.append_data(&mut h, name, *data).unwrap();
        }
        b.into_inner().unwrap().finish().unwrap();
    }

    #[test]
    fn unpacks_a_tar_gz_without_its_top_folder() {
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("llama.tar.gz");
        let top = format!("llama-{ENGINE_TAG}");
        tar_gz(
            &archive,
            &[
                (&format!("{top}/{SERVER_EXE}"), b"#!/bin/sh\n", 0o755),
                (&format!("{top}/lib/libggml.dylib"), b"lib", 0o644),
            ],
        );
        let dest = d.path().join(format!("llama.cpp-{ENGINE_TAG}"));
        // A previous install is replaced; a stale temp folder doesn't matter.
        std::fs::create_dir_all(dest.join("old")).unwrap();
        std::fs::create_dir_all(dest.with_file_name(format!("llama.cpp-{ENGINE_TAG}.tmp")))
            .unwrap();
        unpack(&archive, &dest).unwrap();
        assert!(dest.join(SERVER_EXE).is_file());
        assert_eq!(
            std::fs::read(dest.join("lib/libggml.dylib")).unwrap(),
            b"lib"
        );
        assert!(!dest.join("old").exists());
        assert!(!d
            .path()
            .join(format!("llama.cpp-{ENGINE_TAG}.tmp"))
            .exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dest.join(SERVER_EXE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "the server stays executable");
        }
        assert!(engine_installed(d.path()) || bundled_engine().is_some());
        if bundled_engine().is_none() {
            assert_eq!(engine_pending(d.path()), 0);
        }
    }

    #[test]
    fn an_archive_without_the_server_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("llama.tar.gz");
        tar_gz(&archive, &[("llama-b11213/README.md", b"hi", 0o644)]);
        let dest = d.path().join("engine");
        let err = unpack(&archive, &dest).unwrap_err();
        assert!(err.to_string().contains(SERVER_EXE), "{err}");
        // Nothing is left behind, not even the temp folder.
        assert!(!dest.exists());
        assert!(!d.path().join("engine.tmp").exists());
        // Not an archive at all.
        std::fs::write(&archive, b"not gzip").unwrap();
        assert!(unpack(&archive, &dest).is_err());
        assert!(unpack(&d.path().join("missing.tar.gz"), &dest).is_err());
    }

    #[test]
    fn unpacks_a_zip_and_drops_special_bits() {
        use std::io::Write;
        let d = tempfile::tempdir().unwrap();
        let archive = d.path().join("llama.zip");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        z.add_directory(format!("llama-{ENGINE_TAG}/sub/"), opts)
            .unwrap();
        z.start_file(
            format!("llama-{ENGINE_TAG}/{SERVER_EXE}"),
            opts.unix_permissions(0o4755),
        )
        .unwrap();
        z.write_all(b"exe").unwrap();
        z.start_file("ggml.dll", opts).unwrap();
        z.write_all(b"dll").unwrap();
        // Escaping the folder is skipped, not written.
        z.start_file("../evil", opts).unwrap();
        z.write_all(b"x").unwrap();
        z.finish().unwrap();
        let dest = d.path().join("out").join("engine");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        unpack(&archive, &dest).unwrap();
        assert_eq!(std::fs::read(dest.join(SERVER_EXE)).unwrap(), b"exe");
        assert_eq!(std::fs::read(dest.join("ggml.dll")).unwrap(), b"dll");
        assert!(dest.join("sub").is_dir());
        assert!(!d.path().join("out").join("evil").exists());
        assert!(!d.path().join("evil").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dest.join(SERVER_EXE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o7777, 0o755, "no setuid from an archive");
        }
    }

    #[test]
    fn an_empty_folder_has_no_engine_and_no_models() {
        let d = tempfile::tempdir().unwrap();
        if bundled_engine().is_none() {
            assert!(!engine_installed(d.path()));
            assert_eq!(engine_pending(d.path()), ENGINE.map_or(0, |e| e.size));
        }
        assert!(installed(d.path()).is_empty());
    }

    #[test]
    fn only_complete_model_files_count_as_installed() {
        let d = tempfile::tempdir().unwrap();
        let m = &CATALOG[0];
        // Sparse files: the size is what's checked, nothing is written.
        let f = std::fs::File::create(model_path(d.path(), m)).unwrap();
        f.set_len(m.size - 1).unwrap();
        assert!(installed(d.path()).is_empty());
        f.set_len(m.size).unwrap();
        assert_eq!(
            installed(d.path()).iter().map(|x| x.id).collect::<Vec<_>>(),
            [m.id]
        );
        // Deleting removes the file and any partial download; twice is fine.
        std::fs::write(d.path().join(format!("{}.part", m.file)), b"p").unwrap();
        delete(d.path(), m).unwrap();
        delete(d.path(), m).unwrap();
        assert!(installed(d.path()).is_empty());
        assert!(!d.path().join(format!("{}.part", m.file)).exists());
    }

    #[tokio::test]
    async fn chat_needs_a_downloaded_model_and_the_engine() {
        let d = tempfile::tempdir().unwrap();
        let req = |model: Option<&str>| ChatRequest {
            kind: crate::ProviderKind::Embedded,
            model: model.map(str::to_string),
            system: String::new(),
            messages: vec![],
            lang: "es",
        };
        let cb = |_: crate::Delta| {};
        let cancel = Cancel::new();
        let msg = |r: Result<String>| match r {
            Err(AiError::NotAvailable(m)) => m,
            other => panic!("expected NotAvailable, got {other:?}"),
        };
        assert_eq!(
            msg(chat(d.path(), &req(None), &cb, &cancel).await),
            "elegí un modelo integrado"
        );
        assert_eq!(
            msg(chat(d.path(), &req(Some("gpt-9")), &cb, &cancel).await),
            "elegí un modelo integrado"
        );
        let m = &CATALOG[0];
        assert!(msg(chat(d.path(), &req(Some(m.id)), &cb, &cancel).await)
            .contains("no está descargado"));
        if bundled_engine().is_none() {
            std::fs::File::create(model_path(d.path(), m))
                .unwrap()
                .set_len(m.size)
                .unwrap();
            assert!(msg(chat(d.path(), &req(Some(m.id)), &cb, &cancel).await)
                .contains("falta el motor"));
        }
    }

    /// A local HTTP server answering every request with `status` and `body`
    /// (ignoring `Range`).
    async fn plain_server(status: &'static str, body: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let body = body.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        format!("http://{addr}/m.gguf")
    }

    fn test_model(size: u64, sha256: &'static str) -> CatalogModel {
        CatalogModel {
            id: "t",
            label: "T",
            detail: "",
            file: "m.gguf",
            url: "",
            size,
            sha256,
            min_ram_gb: 0,
        }
    }

    fn sha_of(data: &[u8]) -> &'static str {
        let s: String = Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Box::leak(s.into_boxed_str())
    }

    #[tokio::test]
    async fn a_server_ignoring_the_range_restarts_the_download() {
        let content: Vec<u8> = (0..500u32).map(|i| (i % 13) as u8).collect();
        let url = plain_server("200 OK", content.clone()).await;
        let d = tempfile::tempdir().unwrap();
        let m = test_model(500, sha_of(&content));
        // A partial file the server won't resume, and one that's too long.
        std::fs::write(d.path().join("m.gguf.part"), vec![9u8; 100]).unwrap();
        let p = download_from(d.path(), &m, &url, &|_, _| {}, &Cancel::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), content);
        assert!(!d.path().join("m.gguf.part").exists());
        // Already complete: nothing is downloaded again.
        let again = download_from(
            d.path(),
            &m,
            "http://127.0.0.1:1/x",
            &|_, _| {},
            &Cancel::new(),
        )
        .await
        .unwrap();
        assert_eq!(again, p);
        std::fs::remove_file(&p).unwrap();
        std::fs::write(d.path().join("m.gguf.part"), vec![9u8; 900]).unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        download_from(
            d.path(),
            &m,
            &url,
            &|a, t| seen.lock().unwrap().push((a, t)),
            &Cancel::new(),
        )
        .await
        .unwrap();
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.first(), Some(&(0, 500)), "started over");
        assert_eq!(seen.last(), Some(&(500, 500)));
    }

    #[tokio::test]
    async fn failed_and_short_downloads_are_errors() {
        let d = tempfile::tempdir().unwrap();
        let m = test_model(500, "00");
        let url = plain_server("404 Not Found", b"no".to_vec()).await;
        let e = download_from(d.path(), &m, &url, &|_, _| {}, &Cancel::new())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("HTTP 404"), "{e}");
        // Fewer bytes than the model has: kept to resume later.
        let url = plain_server("200 OK", vec![1u8; 200]).await;
        let e = download_from(d.path(), &m, &url, &|_, _| {}, &Cancel::new())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("200 de 500"), "{e}");
        assert_eq!(
            std::fs::metadata(d.path().join("m.gguf.part"))
                .unwrap()
                .len(),
            200
        );
        // Nobody listening.
        let gone = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            format!("http://{}/m.gguf", l.local_addr().unwrap())
        };
        let e = download_from(d.path(), &m, &gone, &|_, _| {}, &Cancel::new())
            .await
            .unwrap_err();
        assert!(e.to_string().starts_with("no se pudo descargar T"), "{e}");
    }

    #[tokio::test]
    async fn a_cancelled_download_keeps_the_partial_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Sends half the model and then stalls.
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/m.gguf", l.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let _ = s.read(&mut buf).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n")
                .await;
            let _ = s.write_all(&[7u8; 500]).await;
            let _ = s.flush().await;
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        });
        let d = tempfile::tempdir().unwrap();
        let m = test_model(1000, "00");
        let cancel = Cancel::new();
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            c.cancel();
        });
        let r = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            download_from(d.path(), &m, &url, &|_, _| {}, &cancel),
        )
        .await
        .expect("the cancel stops the download");
        assert!(matches!(r, Err(AiError::Cancelled)), "{r:?}");
        assert!(d.path().join("m.gguf.part").exists());
        assert!(!d.path().join("m.gguf").exists());
    }

    /// A stand-in `llama-server`: a shell script.
    #[cfg(unix)]
    fn fake_engine(dir: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let engine = engine_dir(dir);
        std::fs::create_dir_all(&engine).unwrap();
        let exe = engine.join(SERVER_EXE);
        std::fs::write(&exe, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The engine as a process: one that dies while loading the model says
    /// why (its last log lines), and a cancel stops the wait. One test, as
    /// the running engine is one for the whole process.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_engine_process_failing_or_cancelled() {
        if bundled_engine().is_some() {
            return;
        }
        let d = tempfile::tempdir().unwrap();
        let m = &CATALOG[0];
        std::fs::File::create(model_path(d.path(), m))
            .unwrap()
            .set_len(m.size)
            .unwrap();
        // A pid file left by a run that didn't close: read and removed.
        fake_engine(
            d.path(),
            "echo 'llama_model_load: error loading model: bad magic' >&2\nsleep 0.5\nexit 1",
        );
        std::fs::write(engine_dir(d.path()).join("server.pid"), "not a pid").unwrap();
        let req = ChatRequest {
            kind: crate::ProviderKind::Embedded,
            model: Some(m.id.into()),
            system: String::new(),
            messages: vec![],
            lang: "es",
        };
        let cancel = Cancel::new();
        let e = chat(d.path(), &req, &|_| {}, &cancel).await.unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("se cerró al cargar el modelo"), "{msg}");
        assert!(msg.contains("bad magic"), "{msg}");
        // The stale pid file was read, and the failed engine's own removed
        // when it was stopped.
        assert!(!engine_dir(d.path()).join("server.pid").exists());

        // One that never gets ready: the cancel ends the wait and stops it.
        fake_engine(d.path(), "sleep 30");
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            c.cancel();
        });
        let r = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            server::ready(
                server::Slot::Chat,
                &engine_dir(d.path()),
                &model_path(d.path(), m),
                &cancel,
            ),
        )
        .await
        .expect("the cancel ends the wait");
        assert!(matches!(r, Err(AiError::Cancelled)), "{r:?}");

        // Embeddings run in their own server, in embedding mode, with the
        // whole input in one batch; its failure says why, like the chat's.
        let cancel = Cancel::new();
        let e_model = &EMBED_CATALOG[0];
        std::fs::File::create(model_path(d.path(), e_model))
            .unwrap()
            .set_len(e_model.size)
            .unwrap();
        fake_engine(
            d.path(),
            "echo \"$@\" > args.txt\necho 'error loading model: bad magic' >&2\nsleep 0.5\nexit 1",
        );
        let e = embed(d.path(), e_model.id, "zapatillas", &cancel)
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("se cerró al cargar el modelo"), "{e}");
        let args = std::fs::read_to_string(engine_dir(d.path()).join("args.txt")).unwrap();
        assert!(args.contains("--embeddings"), "{args}");
        assert!(args.contains("--ubatch-size 8192"), "{args}");
        assert!(args.contains(e_model.file), "{args}");
        assert!(!engine_dir(d.path()).join("embed-server.pid").exists());
        // A model that isn't downloaded, or isn't an embedding model, is refused.
        let e = embed(d.path(), "bge-m3", "x", &cancel).await.unwrap_err();
        assert!(e.to_string().contains("no está descargado"), "{e}");
        let e = embed(d.path(), m.id, "x", &cancel).await.unwrap_err();
        assert!(matches!(e, AiError::NotAvailable(_)), "{e}");

        // Deleting the model stops an engine that has it loaded; nothing runs now.
        delete(d.path(), m).unwrap();
        shutdown();
    }

    /// End to end with the real engine and the embedding catalog: downloads
    /// llama.cpp and the models (checking their SHA-256) into the folder,
    /// embeds, and checks the meaning comes through. With
    /// `DBINE_TEST_OLLAMA_COMPARE=1` and `nomic-embed-text` pulled in Ollama,
    /// also that Ollama's vector is the built-in one.
    /// `DBINE_TEST_MODELS=<folder> cargo test -p dbine-ai --lib real_engine_embeddings -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn real_engine_embeddings() {
        let dir = PathBuf::from(std::env::var("DBINE_TEST_MODELS").expect("DBINE_TEST_MODELS"));
        let cancel = Cancel::new();
        ensure_engine(&dir, &|_, _| {}, &cancel).await.unwrap();
        let cos = |a: &[f64], b: &[f64]| {
            let dot: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let n = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
            dot / (n(a) * n(b))
        };
        for (m, dims) in EMBED_CATALOG.iter().zip([768, 1024]) {
            if !installed_embed(&dir).iter().any(|x| x.id == m.id) {
                download(&dir, m, &|_, _| {}, &cancel).await.unwrap();
            }
            let e = |t: &'static str| embed(&dir, m.id, t, &cancel);
            let shoes = e("zapatillas rojas para correr").await.unwrap();
            let sport = e("calzado deportivo de color rojo").await.unwrap();
            let bill = e("la factura de la luz vence el lunes").await.unwrap();
            assert_eq!(shoes.len(), dims, "{}", m.id);
            let norm: f64 = shoes.iter().map(|x| x * x).sum::<f64>().sqrt();
            assert!((norm - 1.0).abs() < 1e-3, "{} normalized: {norm}", m.id);
            let (near, far) = (cos(&shoes, &sport), cos(&shoes, &bill));
            println!("{}: near {near:.3} far {far:.3}", m.id);
            assert!(near > far, "{}: {near} vs {far}", m.id);
        }
        if std::env::var("DBINE_TEST_OLLAMA_COMPARE").is_ok() {
            let text = "zapatillas rojas para correr";
            let ours = embed(&dir, "nomic-embed-text-v1.5", text, &cancel)
                .await
                .unwrap();
            let req = crate::embed::EmbedRequest {
                kind: crate::ProviderKind::Ollama,
                model: "nomic-embed-text".into(),
                text: text.into(),
                dims: Some(768),
            };
            let theirs = crate::embed::embed(&req, &crate::Endpoints::default(), &cancel)
                .await
                .unwrap();
            let same = cos(&ours, &theirs);
            println!("built-in vs Ollama nomic-embed-text: cosine {same:.6}");
            assert!(same > 0.999, "{same}");
        }
        shutdown();
    }

    /// End to end with the real engine and a real model: downloads llama.cpp
    /// into the folder and chats. `DBINE_TEST_MODELS=<folder with a catalog
    /// model> cargo test -p dbine-ai -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn real_engine_chat() {
        let dir = PathBuf::from(std::env::var("DBINE_TEST_MODELS").expect("DBINE_TEST_MODELS"));
        let m = installed(&dir)
            .first()
            .copied()
            .expect("a catalog model in DBINE_TEST_MODELS");
        let cancel = Cancel::new();
        ensure_engine(&dir, &|_, _| {}, &cancel).await.unwrap();
        assert!(engine_installed(&dir));
        let req = ChatRequest {
            kind: crate::ProviderKind::Embedded,
            model: Some(m.id.into()),
            system: "Respondé solo con SQL.".into(),
            messages: vec![crate::ChatMessage {
                role: "user".into(),
                content: "Contá las filas de la tabla clientes.".into(),
            }],
            lang: "es",
        };
        let pieces = std::sync::Mutex::new(0);
        let text = chat(&dir, &req, &|_| *pieces.lock().unwrap() += 1, &cancel)
            .await
            .unwrap();
        assert!(text.to_lowercase().contains("count"), "{text}");
        assert!(*pieces.lock().unwrap() > 1, "streamed");
        // The second chat reuses the running server.
        chat(&dir, &req, &|_| {}, &cancel).await.unwrap();
        shutdown();
    }
}
