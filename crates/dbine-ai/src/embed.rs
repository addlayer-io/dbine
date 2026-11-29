//! Text → vector for the vector search: the embeddings endpoint of a
//! provider the user already set up for the assistant. As with the chats,
//! DBine has no service of its own in between.
//!
//! - **Ollama**: `/api/embed` (`/api/embeddings` on servers older than 0.3).
//! - **LM Studio**: `/v1/embeddings`.
//! - **API keys**: `{base}/embeddings` with OpenAI's request and the same key
//!   as the chats: OpenAI, Azure OpenAI (the deployment's name is the model),
//!   Google Gemini (its OpenAI-compatible path), xAI and any OpenAI-compatible
//!   server. Anthropic has no embeddings API.
//! - **The built-in model**: a second `llama-server` with one of
//!   [`crate::embedded::EMBED_CATALOG`]'s models, the weights Ollama serves
//!   under the same names. Nothing leaves the machine.
//! - The Claude Code and Codex CLIs only chat.
//!
//! A vector only finds its neighbours next to vectors from the same model, so
//! the answer's length is checked against the column's dimensions. When the
//! model gives more, it is asked once more for the column's length (OpenAI's
//! and Ollama's `dimensions`); a model that can't shorten its vectors gets
//! the mismatch reported, never a cut vector.

use crate::api;
use crate::detect::ModelInfo;
use crate::{AiError, Cancel, Endpoints, ProviderKind, Result};
use serde_json::{json, Value};
use std::time::Duration;

/// What to turn into a vector, and with which model.
#[derive(Debug, Clone)]
pub struct EmbedRequest {
    pub kind: ProviderKind,
    pub model: String,
    pub text: String,
    /// The vector column's dimensions, when known.
    pub dims: Option<usize>,
}

const TIMEOUT: Duration = Duration::from_secs(60);

/// Whether this provider can embed text at all.
pub fn supported(kind: ProviderKind) -> bool {
    !matches!(
        kind,
        ProviderKind::Anthropic | ProviderKind::ClaudeCode | ProviderKind::Codex
    )
}

fn unsupported(kind: ProviderKind) -> AiError {
    AiError::NotAvailable(format!(
        "{} no genera embeddings: usá el modelo integrado, Ollama, LM Studio o una clave de API de OpenAI, Azure OpenAI, Gemini o un servidor compatible con OpenAI",
        kind.label()
    ))
}

/// The vector of `req.text`, checked against `req.dims`.
pub async fn embed(req: &EmbedRequest, endpoints: &Endpoints, cancel: &Cancel) -> Result<Vec<f64>> {
    if !supported(req.kind) {
        return Err(unsupported(req.kind));
    }
    if req.model.trim().is_empty() {
        return Err(AiError::NotAvailable(format!(
            "elegí un modelo de embeddings de {}",
            req.kind.label()
        )));
    }
    if req.text.trim().is_empty() {
        return Err(AiError::NotAvailable(
            "escribí el texto que querés convertir en vector".into(),
        ));
    }
    let run = async {
        let first = once(req, endpoints, None, cancel).await?;
        match req.dims {
            // The built-in models give their own length only.
            Some(d) if first.len() > d && req.kind != ProviderKind::Embedded => {
                match once(req, endpoints, Some(d), cancel).await {
                    Ok(v) if v.len() == d => Ok(v),
                    Ok(v) => Err(mismatch(req, v.len(), d)),
                    // The model doesn't take `dimensions`: what it gives is the
                    // first answer's length.
                    Err(AiError::Provider(_)) => Err(mismatch(req, first.len(), d)),
                    Err(e) => Err(e),
                }
            }
            Some(d) if first.len() != d => Err(mismatch(req, first.len(), d)),
            _ => Ok(first),
        }
    };
    tokio::select! {
        r = run => r,
        _ = cancel.cancelled() => Err(AiError::Cancelled),
    }
}

fn mismatch(req: &EmbedRequest, got: usize, want: usize) -> AiError {
    AiError::Provider(format!(
        "{} da vectores de {got} dimensiones y la columna tiene {want}: elegí el modelo con el que se generaron sus vectores",
        req.model
    ))
}

async fn once(
    req: &EmbedRequest,
    ep: &Endpoints,
    dims: Option<usize>,
    cancel: &Cancel,
) -> Result<Vec<f64>> {
    match req.kind {
        ProviderKind::Embedded => {
            crate::embedded::embed(&ep.models_dir, &req.model, &req.text, cancel).await
        }
        ProviderKind::Ollama => ollama(&ep.ollama, req, dims).await,
        ProviderKind::LmStudio => {
            openai_style(
                ProviderKind::LmStudio,
                &format!("{}/v1", ep.lmstudio),
                None,
                req,
                dims,
            )
            .await
        }
        kind => match ep.api.get(kind) {
            Some(a) if !a.base.is_empty() => {
                openai_style(kind, &a.base, a.key.as_deref(), req, dims).await
            }
            Some(_) => Err(AiError::NotAvailable(format!(
                "escribí la URL de {} en el asistente",
                kind.label()
            ))),
            None => Err(api::not_configured(kind)),
        },
    }
}

/// OpenAI's `POST {base}/embeddings`.
async fn openai_style(
    kind: ProviderKind,
    base: &str,
    key: Option<&str>,
    req: &EmbedRequest,
    dims: Option<usize>,
) -> Result<Vec<f64>> {
    let mut body = json!({ "model": req.model, "input": req.text });
    if let Some(d) = dims {
        body["dimensions"] = json!(d);
    }
    let resp = api::authorize(kind, api::client().post(format!("{base}/embeddings")), key)
        .timeout(TIMEOUT)
        .json(&body)
        .send()
        .await
        .map_err(|e| api::unreachable(kind, base, &e, key))?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(api::failure(kind, status, &text, key));
    }
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    numbers(v.pointer("/data/0/embedding"), kind.label())
}

/// Ollama's `POST /api/embed`, or `/api/embeddings` when the server is too
/// old to have it (a plain 404 page, not Ollama's JSON error).
async fn ollama(base: &str, req: &EmbedRequest, dims: Option<usize>) -> Result<Vec<f64>> {
    let mut body = json!({ "model": req.model, "input": req.text });
    if let Some(d) = dims {
        body["dimensions"] = json!(d);
    }
    let (status, text) = ollama_post(base, "/api/embed", &body).await?;
    if status == 404 && serde_json::from_str::<Value>(&text).is_err() {
        let body = json!({ "model": req.model, "prompt": req.text });
        let (status, text) = ollama_post(base, "/api/embeddings", &body).await?;
        let v = ollama_answer(status, &text)?;
        return numbers(v.get("embedding"), "Ollama");
    }
    let v = ollama_answer(status, &text)?;
    numbers(v.pointer("/embeddings/0"), "Ollama")
}

async fn ollama_post(base: &str, path: &str, body: &Value) -> Result<(u16, String)> {
    let resp = api::client()
        .post(format!("{base}{path}"))
        .timeout(TIMEOUT)
        .json(body)
        .send()
        .await
        .map_err(|e| crate::ollama::unreachable(base, e))?;
    let status = resp.status().as_u16();
    Ok((status, resp.text().await.unwrap_or_default()))
}

fn ollama_answer(status: u16, text: &str) -> Result<Value> {
    let v: Value = serde_json::from_str(text).unwrap_or_default();
    if (200..300).contains(&status) {
        return Ok(v);
    }
    let msg = v
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| text.chars().take(300).collect());
    Err(AiError::Provider(format!(
        "Ollama: {} (HTTP {status})",
        msg.trim()
    )))
}

/// A JSON array of finite numbers, not empty.
fn numbers(v: Option<&Value>, who: &str) -> Result<Vec<f64>> {
    let out: Option<Vec<f64>> = v
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .and_then(|a| {
            a.iter()
                .map(|x| x.as_f64().filter(|f| f.is_finite()))
                .collect()
        });
    out.ok_or_else(|| AiError::Provider(format!("{who}: la respuesta no trae un vector")))
}

/// Model ids that look like embedding models: the provider's lists don't
/// say which model embeds, so the names do.
pub fn embedding_model(id: &str) -> bool {
    let id = id.to_ascii_lowercase();
    [
        "embed", "bge", "e5-", "minilm", "gte-", "mxbai", "nomic", "arctic",
    ]
    .iter()
    .any(|w| id.contains(w))
}

/// The provider's embedding models, for the search panel's picker; any other
/// model can still be typed by hand.
pub async fn models(kind: ProviderKind, endpoints: &Endpoints) -> Result<Vec<ModelInfo>> {
    if !supported(kind) {
        return Err(unsupported(kind));
    }
    match kind {
        ProviderKind::Embedded => {
            let have = crate::embedded::installed_embed(&endpoints.models_dir);
            Ok(crate::embedded::EMBED_CATALOG
                .iter()
                .map(|m| ModelInfo {
                    id: m.id.into(),
                    detail: Some(if have.iter().any(|h| h.id == m.id) {
                        format!("{} · descargado", m.detail)
                    } else {
                        format!("{} · se descarga la primera vez", m.detail)
                    }),
                })
                .collect())
        }
        ProviderKind::Ollama => Ok(crate::ollama::models(&endpoints.ollama)
            .await?
            .into_iter()
            .filter(|m| embedding_model(&m.id))
            .collect()),
        ProviderKind::LmStudio => {
            list(
                ProviderKind::LmStudio,
                &format!("{}/v1", endpoints.lmstudio),
                None,
            )
            .await
        }
        kind => match endpoints.api.get(kind) {
            Some(a) if !a.base.is_empty() => list(kind, &a.base, a.key.as_deref()).await,
            Some(_) => Err(AiError::NotAvailable(format!(
                "escribí la URL de {} en el asistente",
                kind.label()
            ))),
            None => Err(api::not_configured(kind)),
        },
    }
}

async fn list(kind: ProviderKind, base: &str, key: Option<&str>) -> Result<Vec<ModelInfo>> {
    let resp = api::authorize(kind, api::client().get(format!("{base}/models")), key)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| api::unreachable(kind, base, &e, key))?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(api::failure(kind, status, &body, key));
    }
    Ok(api::parse_models_where(&body, embedding_model))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ApiAccess, ApiStore};
    use crate::fake_server::serve;
    use std::collections::HashMap;

    const KEY: &str = "sk-test-0123456789abcdef";

    fn req(kind: ProviderKind, dims: Option<usize>) -> EmbedRequest {
        EmbedRequest {
            kind,
            model: "text-embedding-3-small".into(),
            text: "red running shoes".into(),
            dims,
        }
    }

    fn with_api(kind: ProviderKind, base: &str) -> Endpoints {
        let store = ApiStore::default();
        store.replace(HashMap::from([(
            kind,
            ApiAccess {
                base: format!("{base}/v1"),
                key: Some(KEY.into()),
                model: None,
            },
        )]));
        Endpoints {
            api: store,
            ..Endpoints::default()
        }
    }

    fn openai_answer(v: &[f64]) -> (u16, &'static str, String) {
        (
            200,
            "application/json",
            json!({ "object": "list", "data": [{ "index": 0, "embedding": v }] }).to_string(),
        )
    }

    #[tokio::test]
    async fn api_providers_post_openais_request_with_their_auth() {
        for kind in [
            ProviderKind::OpenAi,
            ProviderKind::AzureOpenAi,
            ProviderKind::Gemini,
            ProviderKind::Xai,
            ProviderKind::OpenAiCompatible,
        ] {
            let (base, seen) = serve(vec![openai_answer(&[0.5, -0.25, 1.0])]).await;
            let v = embed(&req(kind, Some(3)), &with_api(kind, &base), &Cancel::new())
                .await
                .unwrap();
            assert_eq!(v, vec![0.5, -0.25, 1.0], "{kind:?}");
            let r = &seen.lock().unwrap()[0];
            assert_eq!(
                (r.method.as_str(), r.path.as_str()),
                ("POST", "/v1/embeddings")
            );
            if kind == ProviderKind::AzureOpenAi {
                assert_eq!(r.header("api-key"), Some(KEY));
            } else {
                assert_eq!(
                    r.header("authorization"),
                    Some(format!("Bearer {KEY}").as_str())
                );
            }
            let body: Value = serde_json::from_str(&r.body).unwrap();
            assert_eq!(body["model"], "text-embedding-3-small");
            assert_eq!(body["input"], "red running shoes");
            assert!(body.get("dimensions").is_none(), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn a_longer_vector_is_asked_again_for_the_columns_length() {
        let (base, seen) = serve(vec![
            openai_answer(&[0.1, 0.2, 0.3, 0.4]),
            openai_answer(&[0.1, 0.2]),
        ])
        .await;
        let kind = ProviderKind::OpenAi;
        let v = embed(&req(kind, Some(2)), &with_api(kind, &base), &Cancel::new())
            .await
            .unwrap();
        assert_eq!(v, vec![0.1, 0.2]);
        let s = seen.lock().unwrap();
        assert_eq!(s.len(), 2);
        let second: Value = serde_json::from_str(&s[1].body).unwrap();
        assert_eq!(second["dimensions"], 2);
    }

    #[tokio::test]
    async fn a_model_that_cant_shorten_reports_the_mismatch_never_cuts() {
        let (base, _) = serve(vec![
            openai_answer(&[0.1, 0.2, 0.3, 0.4]),
            (
                400,
                "application/json",
                r#"{"error":{"message":"This model does not support specifying dimensions."}}"#
                    .into(),
            ),
        ])
        .await;
        let kind = ProviderKind::OpenAiCompatible;
        let e = embed(&req(kind, Some(2)), &with_api(kind, &base), &Cancel::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("4 dimensiones") && e.contains("tiene 2"), "{e}");
    }

    #[tokio::test]
    async fn a_shorter_vector_is_a_mismatch_without_asking_again() {
        let (base, seen) = serve(vec![openai_answer(&[0.1, 0.2])]).await;
        let kind = ProviderKind::OpenAi;
        let e = embed(&req(kind, Some(3)), &with_api(kind, &base), &Cancel::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("2 dimensiones") && e.contains("tiene 3"), "{e}");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn errors_never_carry_the_key() {
        let (base, _) = serve(vec![(
            404,
            "application/json",
            format!(r#"{{"error":{{"message":"no model for key {KEY}"}}}}"#),
        )])
        .await;
        let kind = ProviderKind::OpenAiCompatible;
        let e = embed(&req(kind, None), &with_api(kind, &base), &Cancel::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(!e.contains(KEY), "{e}");
        assert!(e.contains("HTTP 404"), "{e}");
    }

    #[tokio::test]
    async fn ollama_uses_api_embed_and_falls_back_on_old_servers() {
        let (base, seen) = serve(vec![(
            200,
            "application/json",
            r#"{"model":"nomic-embed-text","embeddings":[[0.25,0.5]]}"#.into(),
        )])
        .await;
        let ep = Endpoints {
            ollama: base,
            ..Endpoints::default()
        };
        let v = embed(&req(ProviderKind::Ollama, Some(2)), &ep, &Cancel::new())
            .await
            .unwrap();
        assert_eq!(v, vec![0.25, 0.5]);
        assert_eq!(seen.lock().unwrap()[0].path, "/api/embed");

        let (base, seen) = serve(vec![
            (404, "text/plain", "404 page not found".into()),
            (200, "application/json", r#"{"embedding":[1.5,2.5]}"#.into()),
        ])
        .await;
        let ep = Endpoints {
            ollama: base,
            ..Endpoints::default()
        };
        let v = embed(&req(ProviderKind::Ollama, None), &ep, &Cancel::new())
            .await
            .unwrap();
        assert_eq!(v, vec![1.5, 2.5]);
        let s = seen.lock().unwrap();
        assert_eq!(s[1].path, "/api/embeddings");
        let body: Value = serde_json::from_str(&s[1].body).unwrap();
        assert_eq!(body["prompt"], "red running shoes");
    }

    #[tokio::test]
    async fn ollamas_own_404_is_its_error_not_a_fallback() {
        let (base, seen) = serve(vec![(
            404,
            "application/json",
            r#"{"error":"model \"nomic-embed-text\" not found, try pulling it first"}"#.into(),
        )])
        .await;
        let ep = Endpoints {
            ollama: base,
            ..Endpoints::default()
        };
        let e = embed(&req(ProviderKind::Ollama, None), &ep, &Cancel::new())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("try pulling it first"), "{e}");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn lm_studio_uses_its_v1_embeddings() {
        let (base, seen) = serve(vec![openai_answer(&[0.75])]).await;
        let ep = Endpoints {
            lmstudio: base,
            ..Endpoints::default()
        };
        let v = embed(&req(ProviderKind::LmStudio, None), &ep, &Cancel::new())
            .await
            .unwrap();
        assert_eq!(v, vec![0.75]);
        let r = &seen.lock().unwrap()[0];
        assert_eq!(r.path, "/v1/embeddings");
        assert_eq!(r.header("authorization"), None);
    }

    #[tokio::test]
    async fn providers_without_embeddings_say_so_and_send_nothing() {
        for kind in [
            ProviderKind::Anthropic,
            ProviderKind::ClaudeCode,
            ProviderKind::Codex,
        ] {
            assert!(!supported(kind));
            let e = embed(&req(kind, None), &Endpoints::default(), &Cancel::new())
                .await
                .unwrap_err();
            assert!(matches!(e, AiError::NotAvailable(_)), "{kind:?}");
        }
    }

    #[tokio::test]
    async fn empty_text_or_model_is_refused_before_any_call() {
        let mut r = req(ProviderKind::OpenAi, None);
        r.text = "  ".into();
        assert!(embed(&r, &Endpoints::default(), &Cancel::new())
            .await
            .is_err());
        let mut r = req(ProviderKind::OpenAi, None);
        r.model.clear();
        assert!(embed(&r, &Endpoints::default(), &Cancel::new())
            .await
            .is_err());
    }

    #[test]
    fn a_reply_without_a_proper_vector_is_an_error() {
        assert!(numbers(Some(&json!([])), "x").is_err());
        assert!(numbers(Some(&json!([1, "a"])), "x").is_err());
        assert!(numbers(None, "x").is_err());
        assert_eq!(
            numbers(Some(&json!([1, 2.5])), "x").unwrap(),
            vec![1.0, 2.5]
        );
    }

    #[tokio::test]
    async fn the_picker_lists_embedding_models_only() {
        let (base, seen) = serve(vec![(
            200,
            "application/json",
            json!({ "data": [
                { "id": "gpt-4.1", "created": 3 },
                { "id": "text-embedding-3-large", "created": 2 },
                { "id": "models/gemini-embedding-001", "created": 1 },
                { "id": "whisper-1", "created": 4 }
            ]})
            .to_string(),
        )])
        .await;
        let kind = ProviderKind::OpenAi;
        let got: Vec<String> = models(kind, &with_api(kind, &base))
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(got, ["text-embedding-3-large", "gemini-embedding-001"]);
        assert_eq!(seen.lock().unwrap()[0].path, "/v1/models");
        assert!(embedding_model("nomic-embed-text:latest"));
        assert!(embedding_model("bge-m3"));
        assert!(embedding_model("multilingual-e5-large"));
        assert!(!embedding_model("qwen2.5-coder:7b"));
    }
}

/// Against a real Ollama with an embedding model pulled:
/// `DBINE_TEST_OLLAMA_EMBED=all-minilm cargo test -p dbine-ai --lib live_ollama -- --ignored`.
#[cfg(test)]
mod live {
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn live_ollama_embeds_and_shortens_or_reports() {
        let model = std::env::var("DBINE_TEST_OLLAMA_EMBED").expect("DBINE_TEST_OLLAMA_EMBED");
        let ep = Endpoints::default();
        let mut req = EmbedRequest {
            kind: ProviderKind::Ollama,
            model,
            text: "zapatillas rojas para correr".into(),
            dims: None,
        };
        let full = embed(&req, &ep, &Cancel::new()).await.unwrap();
        assert!(full.len() >= 64, "{}", full.len());
        req.dims = Some(full.len());
        assert_eq!(
            embed(&req, &ep, &Cancel::new()).await.unwrap().len(),
            full.len()
        );
        req.dims = Some(full.len() / 2);
        match embed(&req, &ep, &Cancel::new()).await {
            Ok(v) => assert_eq!(v.len(), full.len() / 2),
            Err(e) => assert!(e.to_string().contains("dimensiones"), "{e}"),
        }
        req.dims = Some(full.len() + 1);
        assert!(embed(&req, &ep, &Cancel::new()).await.is_err());
        let names: Vec<String> = models(ProviderKind::Ollama, &ep)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert!(names.iter().any(|n| n.starts_with(&req.model)), "{names:?}");
    }
}

#[cfg(test)]
mod built_in {
    use super::*;

    #[tokio::test]
    async fn the_built_in_catalog_is_offered_and_a_missing_model_is_said() {
        let d = tempfile::tempdir().unwrap();
        let ep = Endpoints {
            models_dir: d.path().to_path_buf(),
            ..Endpoints::default()
        };
        assert!(supported(ProviderKind::Embedded));
        let list = models(ProviderKind::Embedded, &ep).await.unwrap();
        let ids: Vec<&str> = list.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["nomic-embed-text-v1.5", "bge-m3"]);
        assert!(list[0].detail.as_deref().unwrap().contains("se descarga"));
        let req = EmbedRequest {
            kind: ProviderKind::Embedded,
            model: "bge-m3".into(),
            text: "hola".into(),
            dims: Some(1024),
        };
        let e = embed(&req, &ep, &Cancel::new()).await.unwrap_err();
        assert!(e.to_string().contains("no está descargado"), "{e}");
    }
}
