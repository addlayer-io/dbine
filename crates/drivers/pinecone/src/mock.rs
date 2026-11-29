//! A Pinecone stand-in for the unit tests: a local HTTP server that answers
//! the control plane and every index's data plane on one address (each
//! index's `host` is that address), with the answers a test gives, and
//! records what it was sent. Pinecone Local doesn't speak backups,
//! schedules, imports, namespaces or document indexes, so the session's
//! own handling of them is checked here; the requests' shapes are checked
//! against Pinecone's OpenAPI specs (tests/spec.rs).

use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A request the stand-in got.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: String,
    /// With its query string.
    pub path: String,
    /// `X-Pinecone-API-Version`.
    pub version: String,
    /// The `Host` header (which index's host it went to).
    pub host: String,
    pub body: String,
}

type Answer = dyn Fn(&str, &Seen) -> (u16, String) + Send + Sync;

pub struct Mock {
    /// `http://127.0.0.1:<port>`.
    pub url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    /// Every request so far.
    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// The requests of one method whose path starts with `prefix`.
    pub fn sent(&self, method: &str, prefix: &str) -> Vec<Seen> {
        self.seen()
            .into_iter()
            .filter(|s| s.method == method && s.path.starts_with(prefix))
            .collect()
    }

    /// A session of the connection to the stand-in.
    pub async fn session(&self, read_only: bool, database: Option<&str>) -> crate::PineconeSession {
        let mut cfg = dbine_driver::ConnectionConfig {
            driver: "pinecone".into(),
            host: self.url.clone(),
            read_only,
            ..Default::default()
        };
        cfg.options.insert("api_key".into(), "test-key".into());
        cfg.options.insert(
            "project_id".into(),
            "0ce9acea-7e07-4eb3-aa61-3a24f11e29aa".into(),
        );
        crate::Pinecone::session(&cfg, database)
            .await
            .expect("connect to the stand-in")
    }
}

/// Starts the stand-in. `answer` gets the stand-in's host and a request,
/// and gives the status and the body (JSON); a path it doesn't know is
/// best answered 404, as Pinecone does.
pub async fn serve(answer: impl Fn(&str, &Seen) -> (u16, String) + Send + Sync + 'static) -> Mock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = listener.local_addr().unwrap().to_string();
    let seen: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let answer: Arc<Answer> = Arc::new(answer);
    let (h, s) = (host.clone(), seen.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (h, s, answer) = (h.clone(), s.clone(), answer.clone());
            tokio::spawn(async move {
                let Some(req) = read_request(&mut sock).await else {
                    return;
                };
                s.lock().unwrap().push(req.clone());
                let (status, body) = answer(&h, &req);
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    Mock {
        url: format!("http://{host}"),
        seen,
    }
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<Seen> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut length = 0usize;
    let mut version = String::new();
    let mut host = String::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            match k.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = v.trim().parse().unwrap_or(0),
                "x-pinecone-api-version" => version = v.trim().to_string(),
                "host" => host = v.trim().to_string(),
                _ => {}
            }
        }
    }
    while buf.len() < head_end + length {
        let n = sock.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    let body = String::from_utf8_lossy(&buf[head_end..]).to_string();
    Some(Seen {
        method,
        path,
        version,
        host,
        body,
    })
}

/// A ready serverless index of the stand-in, by `GET /indexes`' shape.
pub fn serverless(name: &str, host: &str) -> String {
    format!(
        r#"{{"name":"{name}","dimension":3,"metric":"cosine","host":"{host}","spec":{{"serverless":{{"cloud":"aws","region":"us-east-1"}}}},"status":{{"ready":true,"state":"Ready"}},"vector_type":"dense","deletion_protection":"disabled"}}"#
    )
}

/// A ready pod index of the stand-in.
pub fn pod(name: &str, host: &str) -> String {
    format!(
        r#"{{"name":"{name}","dimension":3,"metric":"cosine","host":"{host}","spec":{{"pod":{{"environment":"us-east-1-aws","pod_type":"p1.x1","pods":1,"replicas":1,"shards":1,"source_collection":"films-2026"}}}},"status":{{"ready":true,"state":"Ready"}},"vector_type":"dense","deletion_protection":"enabled"}}"#
    )
}
