//! Weaviate's gRPC API, the search API its clients use (its GraphQL is
//! deprecated: new Weaviate Cloud clusters come without it, and the rest
//! lose it on 2026-12-01 or 2027-05-01). DBine reads through it: the
//! browse, the transfers' cursor and filtered reads, the vectors' sizes,
//! the row estimates and the console's `SEARCH` and `AGGREGATE`.
//!
//! - **Where.** The gRPC port (`grpc_port`, 50051 by default) on the same
//!   server, or another name (`grpc_host`). Weaviate Cloud serves it at
//!   `grpc-<host>` on 443 (`<id>.grpc.<domain>` for the older
//!   `*.weaviate.network` clusters), as its clients connect.
//! - **TLS** as the REST side has it: plain when REST is, else verified
//!   (the CA file as the only trust anchor when there is one, else the
//!   system's and the web's roots), or, when the chain isn't verified, the
//!   certificate pinned for the connection (see `dbine_tls::PinVerifier`).
//! - **The key** goes as `authorization: Bearer <key>`, as REST sends it.
//! - **gRPC-Web.** When the gRPC port can't be reached (not published, a
//!   firewall, TLS only in front of REST) or the connection goes through an
//!   SSH tunnel (which carries the REST port only), the same calls go as
//!   gRPC-Web to `/v1/grpc-web/` on the REST port, which Weaviate serves
//!   from 1.38.3 on. Without either, the reads say what to set.

pub mod json;
pub mod proto;

use dbine_driver::{ConnectionConfig, Error, Field, Result, TlsLevel, TlsRole, TUNNEL_ORIGIN_HOST};
use dbine_driver_elasticsearch::tls::HttpTls;
use proto::{
    AggregateReply, AggregateRequest, Filters, PropertiesRequest, RefPropertiesRequest,
    SearchReply, SearchRequest, SearchResult,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::codegen::http::Uri;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

/// The connection's options: the gRPC port and, when it isn't the REST
/// server's, the gRPC server's name.
pub const GRPC_PORT: &str = "grpc_port";
pub const GRPC_HOST: &str = "grpc_host";

/// Weaviate's own default.
pub const DEFAULT_PORT: u16 = 50051;

const SERVICE: &str = "/weaviate.v1.Weaviate/";

/// The largest answer read (tonic's own limit is 4 MB: a page of objects
/// with their vectors goes past it).
const MAX_ANSWER: usize = 512 * 1024 * 1024;
/// The largest request sent (Weaviate takes about 100 MB by default).
const MAX_REQUEST: usize = 100 * 1024 * 1024;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Where the gRPC API is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub host: String,
    pub port: u16,
}

impl std::fmt::Display for Address {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.host.contains(':') {
            write!(f, "[{}]:{}", self.host, self.port)
        } else {
            write!(f, "{}:{}", self.host, self.port)
        }
    }
}

/// A host as typed (`name`, `name:port`, `[v6]:port`, a URL): its name
/// (an IPv6 address without brackets) and its port, if it names one.
pub fn split_host(raw: &str) -> (String, Option<u16>) {
    let h = raw.trim();
    let h = h.split_once("://").map_or(h, |(_, rest)| rest);
    let h = h.split('/').next().unwrap_or_default();
    if let Some(rest) = h.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((name, tail)) => (
                name.to_string(),
                tail.strip_prefix(':').and_then(|p| p.parse().ok()),
            ),
            None => (rest.to_string(), None),
        };
    }
    match h.split_once(':') {
        // One colon: a port. More: a bare IPv6 address.
        Some((name, port)) if !port.contains(':') => (name.to_string(), port.parse().ok()),
        _ => (h.to_string(), None),
    }
}

/// A Weaviate Cloud host's gRPC name: `grpc-<host>`, or `<id>.grpc.<domain>`
/// for the older `*.weaviate.network` clusters (as Weaviate's clients
/// connect). `None`: not Weaviate Cloud.
fn cloud_grpc_host(host: &str) -> Option<String> {
    let h = host.to_ascii_lowercase();
    if h.ends_with(".weaviate.network") {
        let (id, domain) = host.split_once('.')?;
        return Some(format!("{id}.grpc.{domain}"));
    }
    (h.ends_with(".weaviate.cloud") && !h.starts_with("grpc-")).then(|| format!("grpc-{host}"))
}

fn port_option(cfg: &ConnectionConfig) -> Result<Option<u16>> {
    match cfg.option(GRPC_PORT).map(str::trim).filter(|p| !p.is_empty()) {
        None => Ok(None),
        Some(p) => p.parse::<u16>().ok().filter(|p| *p > 0).map(Some).ok_or_else(|| {
            Error::Connect(format!(
                "«{p}» no es un puerto: el puerto gRPC es un número entre 1 y 65535, o vacío para el de Weaviate (50051, o 443 en Weaviate Cloud)."
            ))
        }),
    }
}

/// Where the connection's gRPC API is: `grpc_host` (with its own port, if
/// it says one) or the server's name, Weaviate Cloud's own name for it;
/// `grpc_port`, else 443 on Weaviate Cloud and 50051 elsewhere.
pub fn address(cfg: &ConnectionConfig) -> Result<Address> {
    let port = port_option(cfg)?;
    let typed = cfg
        .option(GRPC_HOST)
        .map(str::trim)
        .filter(|h| !h.is_empty());
    let (host, own_port, cloud) = match typed {
        Some(h) => {
            let (name, p) = split_host(h);
            let cloud = cloud_grpc_host(&name).is_some() || name.ends_with(".weaviate.cloud");
            (name, p, cloud)
        }
        None => {
            // The real server through a tunnel (the gRPC side doesn't go
            // through it, see `Grpc::connect`).
            let raw = cfg
                .option(TUNNEL_ORIGIN_HOST)
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .unwrap_or(&cfg.host);
            let (name, _) = split_host(raw);
            let name = if name.is_empty() {
                "localhost".to_string()
            } else {
                name
            };
            match cloud_grpc_host(&name) {
                Some(g) => (g, None, true),
                None => (name, None, false),
            }
        }
    };
    let port = port
        .or(own_port)
        .unwrap_or(if cloud { 443 } else { DEFAULT_PORT });
    Ok(Address { host, port })
}

/// An error with its whole chain of reasons (tonic's own text is just
/// "transport error").
fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut text = e.to_string();
    let mut cur = e.source();
    while let Some(x) = cur {
        let s = x.to_string();
        if !text.contains(&s) {
            text.push_str(": ");
            text.push_str(&s);
        }
        cur = x.source();
    }
    text
}

/// A gRPC status's message as Weaviate wrote it (gRPC-Web percent-encodes
/// it).
fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The server's refusal as DBine's error, with what to do when DBine
/// knows.
pub fn status_error(method: &str, code: tonic::Code, message: &str) -> Error {
    use tonic::Code;
    let message = message.trim();
    let message = if message.is_empty() {
        format!("{code:?}")
    } else {
        crate::explain(message)
    };
    match code {
        Code::Unauthenticated => Error::AuthFailed(message),
        Code::Unavailable => Error::Connect(format!(
            "La API gRPC de Weaviate no está disponible: {message}"
        )),
        Code::Cancelled => Error::Cancelled,
        Code::Unimplemented => Error::Query(format!(
            "Este servidor no tiene {method} en su API gRPC (Weaviate lo agregó en una versión posterior): {message}"
        )),
        Code::DeadlineExceeded => Error::Query(format!(
            "Weaviate no terminó {method} a tiempo: {message}"
        )),
        _ => Error::Query(message),
    }
}

/// How the calls travel.
#[derive(Clone)]
enum Transport {
    /// gRPC on its port.
    Grpc(Channel, Address),
    /// gRPC-Web on the REST port, with the REST client (its TLS and key).
    Web {
        client: reqwest::Client,
        base: String,
    },
    /// Neither answers: why, to say on each read.
    Unavailable(String),
}

/// The connection's gRPC API.
#[derive(Clone)]
pub struct Grpc {
    transport: Transport,
    auth: Option<MetadataValue<Ascii>>,
}

/// The TLS the gRPC side takes: tonic's own for a verified chain (the CA
/// file as the only roots, else the system's and the web's), DBine's
/// rustls config through [`TlsConnect`] otherwise (the pinned certificate,
/// or the chain without the name).
enum GrpcTls {
    Plain,
    Verified(ClientTlsConfig),
    Custom(Arc<dbine_tls::rustls::ClientConfig>),
}

fn ca_file<'a>(cfg: &'a ConnectionConfig, fields: &'a [Field]) -> Option<(&'static str, &'a str)> {
    fields
        .iter()
        .find(|f| matches!(f.tls, Some(TlsRole::CaFile { .. })))
        .and_then(|f| Some((f.key, cfg.tls_value(f)?.trim())))
        .filter(|(_, p)| !p.is_empty())
}

fn grpc_tls(
    cfg: &ConnectionConfig,
    fields: &[Field],
    rest: &HttpTls,
    host: &str,
) -> Result<GrpcTls> {
    let h2 = |mut c: dbine_tls::rustls::ClientConfig| {
        c.alpn_protocols = vec![b"h2".to_vec()];
        GrpcTls::Custom(Arc::new(c))
    };
    match rest.level {
        TlsLevel::Off => Ok(GrpcTls::Plain),
        TlsLevel::Unverified => {
            // The pin REST holds: the saved one, or the one it just saw.
            let pin = dbine_tls::pin_of(cfg).or_else(|| rest.pin_seen());
            let (c, _) = dbine_tls::pinned_config(pin)?;
            Ok(h2(c))
        }
        TlsLevel::VerifyCa => {
            let roots = match ca_file(cfg, fields) {
                Some((key, path)) => {
                    let mut r = dbine_tls::rustls::RootCertStore::empty();
                    dbine_tls::add_roots(&mut r, dbine_tls::read_ca_file(path, key)?, key)?;
                    r
                }
                None => dbine_tls::system_roots(),
            };
            Ok(h2(dbine_tls::ca_only_config(roots)?))
        }
        _ => {
            // tonic builds its config with the process's provider: ring,
            // as the app and the driver host install it.
            let _ = dbine_tls::rustls::crypto::ring::default_provider().install_default();
            let mut tls = ClientTlsConfig::new().domain_name(host.to_string());
            match ca_file(cfg, fields) {
                Some((key, path)) => {
                    let pem = std::fs::read(path).map_err(|e| {
                        Error::Connect(format!("No se pudo leer {key} ({path}): {e}"))
                    })?;
                    tls = tls.ca_certificate(Certificate::from_pem(pem));
                }
                None => tls = tls.with_native_roots().with_webpki_roots(),
            }
            Ok(GrpcTls::Verified(tls))
        }
    }
}

/// A TLS connection with DBine's own rustls config (see [`GrpcTls`]).
#[derive(Clone)]
struct TlsConnect {
    config: Arc<dbine_tls::rustls::ClientConfig>,
    addr: Address,
}

type Io = hyper_util::rt::TokioIo<tokio_rustls::client::TlsStream<tokio::net::TcpStream>>;

impl tonic::codegen::Service<Uri> for TlsConnect {
    type Response = Io;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = std::io::Result<Io>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Uri) -> Self::Future {
        let me = self.clone();
        Box::pin(async move {
            let name = dbine_tls::rustls::pki_types::ServerName::try_from(me.addr.host.clone())
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
            let tcp = tokio::net::TcpStream::connect((me.addr.host.as_str(), me.addr.port)).await?;
            let _ = tcp.set_nodelay(true);
            let tls = tokio_rustls::TlsConnector::from(me.config)
                .connect(name, tcp)
                .await?;
            Ok(hyper_util::rt::TokioIo::new(tls))
        })
    }
}

/// The channel to `addr`, opened (5 s at most).
/// Why the channel didn't open.
enum OpenFail {
    /// The server didn't answer in time.
    Timeout,
    /// What tonic says (the transport's own text).
    Failed(String),
}

async fn open(addr: &Address, tls: GrpcTls) -> std::result::Result<Channel, OpenFail> {
    let scheme = if matches!(tls, GrpcTls::Verified(_)) {
        "https"
    } else {
        "http"
    };
    let url = format!("{scheme}://{addr}");
    let mut ep = Endpoint::from_shared(url.clone())
        .map_err(|e| OpenFail::Failed(chain(&e)))?
        .connect_timeout(CONNECT_TIMEOUT)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .http2_keep_alive_interval(Duration::from_secs(30));
    if let GrpcTls::Verified(t) = &tls {
        ep = ep
            .tls_config(t.clone())
            .map_err(|e| OpenFail::Failed(chain(&e)))?;
    }
    let opening = async {
        match tls {
            GrpcTls::Plain | GrpcTls::Verified(_) => ep.connect().await,
            GrpcTls::Custom(config) => {
                ep.connect_with_connector(TlsConnect {
                    config,
                    addr: addr.clone(),
                })
                .await
            }
        }
    };
    match tokio::time::timeout(CONNECT_TIMEOUT * 2, opening).await {
        Err(_) => Err(OpenFail::Timeout),
        Ok(Err(e)) => Err(OpenFail::Failed(chain(&e))),
        Ok(Ok(ch)) => Ok(ch),
    }
}

/// A gRPC-Web frame: its flag, its length and the message.
pub fn web_frame(message: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(message.len() + 5);
    out.push(0);
    out.extend_from_slice(&(message.len() as u32).to_be_bytes());
    out.extend_from_slice(message);
    out
}

/// A gRPC-Web answer: the message of its data frame, and the status of its
/// trailers (or of the headers, `headers`, for an answer without frames).
/// `None`: it isn't gRPC-Web at all.
pub fn web_answer(
    headers: &[(String, String)],
    body: &[u8],
) -> Option<(Option<Vec<u8>>, i32, String)> {
    let header = |k: &str| {
        headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    let (mut message, mut status, mut text) = (None, header("grpc-status"), header("grpc-message"));
    let mut i = 0;
    while i + 5 <= body.len() {
        let flag = body[i];
        let len = u32::from_be_bytes([body[i + 1], body[i + 2], body[i + 3], body[i + 4]]) as usize;
        let start = i + 5;
        let end = start.checked_add(len).filter(|e| *e <= body.len())?;
        let data = &body[start..end];
        if flag & 0x80 != 0 {
            for line in String::from_utf8_lossy(data).split("\r\n") {
                if let Some((k, v)) = line.split_once(':') {
                    match k.trim().to_ascii_lowercase().as_str() {
                        "grpc-status" => status = Some(v.trim().to_string()),
                        "grpc-message" => text = Some(v.trim().to_string()),
                        _ => {}
                    }
                }
            }
        } else if message.is_none() {
            message = Some(data.to_vec());
        }
        i = end;
    }
    let status = status?.parse::<i32>().ok()?;
    Some((
        message,
        status,
        text.map(|t| percent_decoded(&t)).unwrap_or_default(),
    ))
}

impl Grpc {
    /// The gRPC API of the connection whose REST side is `client` at
    /// `base` with `tls`: its port when it opens, else gRPC-Web on the REST
    /// port when the server serves it. Never fails: without either, each
    /// read says why.
    pub async fn connect(
        cfg: &ConnectionConfig,
        fields: &[Field],
        tls: &HttpTls,
        client: &reqwest::Client,
        base: &str,
    ) -> Result<Grpc> {
        let auth = match cfg
            .option("api_key")
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            Some(key) => Some(
                format!("Bearer {key}")
                    .parse::<MetadataValue<Ascii>>()
                    .map_err(|_| {
                        Error::Connect(
                            "La clave de API tiene caracteres que gRPC no acepta.".into(),
                        )
                    })?,
            ),
            None => None,
        };
        let addr = address(cfg)?;
        let tunnelled = cfg
            .option(TUNNEL_ORIGIN_HOST)
            .is_some_and(|h| !h.trim().is_empty());
        let web = Transport::Web {
            client: client.clone(),
            base: base.to_string(),
        };
        // Why there's no gRPC port, if there's no gRPC-Web either: one
        // sentence per reason.
        let unavailable = if tunnelled {
            "DBine lee Weaviate por su API gRPC, pero la conexión pasa por un túnel SSH, que lleva solo el puerto REST, y ese puerto no responde gRPC-Web (Weaviate 1.38.3 o posterior). Usá un Weaviate 1.38.3 o posterior, o conectate sin túnel a su puerto gRPC.".to_string()
        } else {
            match open(&addr, grpc_tls(cfg, fields, tls, &addr.host)?).await {
                Ok(ch) => {
                    return Ok(Grpc {
                        transport: Transport::Grpc(ch, addr),
                        auth,
                    })
                }
                Err(OpenFail::Timeout) => format!(
                    "DBine lee Weaviate por su API gRPC y {addr} no respondió a tiempo; tampoco hay gRPC-Web en el puerto REST (Weaviate 1.38.3 o posterior). Revisá el puerto gRPC de la conexión (50051 por omisión, 443 en Weaviate Cloud) y que el servidor lo publique."
                ),
                Err(OpenFail::Failed(e)) => format!(
                    "DBine lee Weaviate por su API gRPC y no pudo abrir {addr} ({e}); tampoco hay gRPC-Web en el puerto REST (Weaviate 1.38.3 o posterior). Revisá el puerto gRPC de la conexión (50051 por omisión, 443 en Weaviate Cloud) y que el servidor lo publique."
                ),
            }
        };
        let g = Grpc {
            transport: web,
            auth: auth.clone(),
        };
        if g.web_served().await {
            tracing::debug!("Weaviate: gRPC-Web on the REST port (tunnelled: {tunnelled})");
            return Ok(g);
        }
        Ok(Grpc {
            transport: Transport::Unavailable(unavailable),
            auth,
        })
    }

    /// Whether the REST port answers gRPC-Web (an empty request gets a
    /// gRPC status, not REST's 404).
    async fn web_served(&self) -> bool {
        let Transport::Web { .. } = &self.transport else {
            return false;
        };
        match self.web_call("TenantsGet", Vec::new()).await {
            Ok(WebAnswer::Message(_)) => true,
            Ok(WebAnswer::NotServed(..)) => false,
            Err(e) => !matches!(e, Error::Connect(_)),
        }
    }

    /// How the calls travel, for the server's properties.
    pub fn describe(&self) -> String {
        match &self.transport {
            Transport::Grpc(_, a) => format!("gRPC en {a}"),
            Transport::Web { .. } => "gRPC-Web en el puerto REST (/v1/grpc-web/)".into(),
            Transport::Unavailable(_) => "no disponible".into(),
        }
    }

    /// One unary call of the `Weaviate` service.
    pub async fn call<Req, Resp>(&self, method: &str, req: Req) -> Result<Resp>
    where
        Req: prost::Message + Send + Sync + 'static,
        Resp: prost::Message + Default + Send + Sync + 'static,
    {
        match &self.transport {
            Transport::Grpc(channel, _) => {
                let mut grpc = tonic::client::Grpc::new(channel.clone())
                    .max_decoding_message_size(MAX_ANSWER)
                    .max_encoding_message_size(MAX_REQUEST);
                grpc.ready().await.map_err(|e| {
                    Error::Connect(format!(
                        "La API gRPC de Weaviate no está disponible: {}",
                        chain(&e)
                    ))
                })?;
                let mut request = tonic::Request::new(req);
                if let Some(a) = &self.auth {
                    request.metadata_mut().insert("authorization", a.clone());
                }
                let path = PathAndQuery::try_from(format!("{SERVICE}{method}"))
                    .map_err(|e| Error::Query(e.to_string()))?;
                let codec = tonic_prost::ProstCodec::<Req, Resp>::default();
                grpc.unary(request, path, codec)
                    .await
                    .map(tonic::Response::into_inner)
                    .map_err(|st| status_error(method, st.code(), st.message()))
            }
            Transport::Web { .. } => {
                let bytes = match self.web_call(method, req.encode_to_vec()).await? {
                    WebAnswer::Message(b) => b,
                    WebAnswer::NotServed(status, text) => {
                        return Err(Error::Query(format!(
                            "El puerto REST no respondió como gRPC-Web (HTTP {status}): {text}"
                        )))
                    }
                };
                Resp::decode(bytes.as_slice()).map_err(|e| {
                    Error::Query(format!(
                        "Weaviate respondió {method} con un mensaje que DBine no entiende: {e}"
                    ))
                })
            }
            Transport::Unavailable(why) => Err(Error::Query(why.clone())),
        }
    }

    /// One unary call as gRPC-Web: the answer's message.
    async fn web_call(&self, method: &str, message: Vec<u8>) -> Result<WebAnswer> {
        let Transport::Web { client, base } = &self.transport else {
            return Err(Error::State("gRPC-Web".into()));
        };
        let resp = client
            .post(format!("{base}/v1/grpc-web/weaviate.v1.Weaviate/{method}"))
            .header(reqwest::header::CONTENT_TYPE, "application/grpc-web+proto")
            .header(reqwest::header::ACCEPT, "application/grpc-web+proto")
            .header("x-grpc-web", "1")
            .body(web_frame(&message))
            .send()
            .await
            .map_err(dbine_driver_elasticsearch::http::net_err)?;
        let status = resp.status().as_u16();
        let headers: Vec<(String, String)> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
            .collect();
        let body = resp
            .bytes()
            .await
            .map_err(dbine_driver_elasticsearch::http::net_err)?;
        match web_answer(&headers, &body) {
            None => Ok(WebAnswer::NotServed(
                status,
                crate::error_text(status, &String::from_utf8_lossy(&body)),
            )),
            Some((_, code, text)) if code != 0 => {
                Err(status_error(method, tonic::Code::from_i32(code), &text))
            }
            Some((message, _, _)) => Ok(WebAnswer::Message(message.unwrap_or_default())),
        }
    }

    /// One search, as Weaviate's clients send it (the `uses_*_api` flags
    /// on: properties as `Value`s, vectors as bytes with their type). A
    /// reference to several collections asked once per collection goes in
    /// one request per collection after the first (Weaviate 1.41 answers
    /// every one with the first's objects), merged by object.
    pub async fn search(&self, mut req: SearchRequest) -> Result<SearchReply> {
        flags(&mut req);
        let extra = split_refs(&mut req);
        let mut reply: SearchReply = self.call("Search", req.clone()).await?;
        for r in extra {
            let ids = result_ids(&reply);
            if ids.is_empty() {
                break;
            }
            let mut more = SearchRequest {
                collection: req.collection.clone(),
                tenant: req.tenant.clone(),
                consistency_level: req.consistency_level,
                limit: ids.len() as u32,
                filters: Some(id_in(&ids)),
                properties: Some(PropertiesRequest {
                    ref_properties: vec![r],
                    ..Default::default()
                }),
                metadata: Some(proto::MetadataRequest {
                    uuid: true,
                    ..Default::default()
                }),
                ..Default::default()
            };
            flags(&mut more);
            let other: SearchReply = self.call("Search", more).await?;
            merge_refs(&mut reply, &other);
        }
        Ok(reply)
    }

    pub async fn aggregate(&self, req: AggregateRequest) -> Result<AggregateReply> {
        self.call("Aggregate", req).await
    }
}

/// What the REST port answered a gRPC-Web call: the message, or an answer
/// that isn't gRPC-Web (REST's own, when the server doesn't serve it) with
/// its status and text.
enum WebAnswer {
    Message(Vec<u8>),
    NotServed(u16, String),
}

/// The flags Weaviate's clients send on every search: properties as
/// `Value`s (1.25), vectors with their name and type (1.27).
#[allow(deprecated)]
pub fn flags(req: &mut SearchRequest) {
    req.uses_123_api = true;
    req.uses_125_api = true;
    req.uses_127_api = true;
}

/// A filter on the objects' ids: `_id` among `ids`.
pub fn id_in(ids: &[String]) -> Filters {
    Filters {
        operator: proto::filters::Operator::ContainsAny as i32,
        target: Some(proto::FilterTarget {
            target: Some(proto::filter_target::Target::Property("_id".into())),
        }),
        test_value: Some(proto::filters::TestValue::ValueTextArray(
            proto::TextArray {
                values: ids.to_vec(),
            },
        )),
        ..Default::default()
    }
}

/// Every object of a reply (those in groups too).
fn results_mut(reply: &mut SearchReply) -> impl Iterator<Item = &mut SearchResult> {
    reply.results.iter_mut().chain(
        reply
            .group_by_results
            .iter_mut()
            .flat_map(|g| g.objects.iter_mut()),
    )
}

fn result_ids(reply: &SearchReply) -> Vec<String> {
    let mut ids: Vec<String> = reply
        .results
        .iter()
        .chain(reply.group_by_results.iter().flat_map(|g| g.objects.iter()))
        .filter_map(|r| r.metadata.as_ref().map(|m| m.id.clone()))
        .filter(|id| !id.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

/// Takes out of `req` each reference asked again with another collection
/// (the first ask of each property stays).
fn split_refs(req: &mut SearchRequest) -> Vec<RefPropertiesRequest> {
    let Some(props) = req.properties.as_mut() else {
        return Vec::new();
    };
    let mut seen: Vec<String> = Vec::new();
    let mut extra = Vec::new();
    props.ref_properties.retain(|r| {
        if seen.contains(&r.reference_property) {
            extra.push(r.clone());
            false
        } else {
            seen.push(r.reference_property.clone());
            true
        }
    });
    extra
}

/// `other`'s references added to the same objects of `reply`.
fn merge_refs(reply: &mut SearchReply, other: &SearchReply) {
    for r in results_mut(reply) {
        let Some(id) = r.metadata.as_ref().map(|m| m.id.clone()) else {
            continue;
        };
        let Some(found) = other
            .results
            .iter()
            .find(|o| o.metadata.as_ref().is_some_and(|m| m.id == id))
        else {
            continue;
        };
        let refs = found
            .properties
            .as_ref()
            .map(|p| p.ref_props.clone())
            .unwrap_or_default();
        let props = r.properties.get_or_insert_with(Default::default);
        props.ref_props.extend(refs);
        props.ref_props_requested = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(host: &str, opts: &[(&str, &str)]) -> ConnectionConfig {
        ConnectionConfig {
            host: host.into(),
            options: opts
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            ..Default::default()
        }
    }

    fn at(host: &str, opts: &[(&str, &str)]) -> String {
        address(&cfg(host, opts)).unwrap().to_string()
    }

    #[test]
    fn the_grpc_address_follows_the_server_and_weaviate_cloud() {
        assert_eq!(at("localhost", &[]), "localhost:50051");
        assert_eq!(at("", &[]), "localhost:50051");
        assert_eq!(at("http://10.0.0.5:8080/", &[]), "10.0.0.5:50051");
        assert_eq!(
            at("db.example.com", &[(GRPC_PORT, "25068")]),
            "db.example.com:25068"
        );
        assert_eq!(at("[::1]", &[]), "[::1]:50051");
        // Weaviate Cloud: its own name for gRPC, on 443.
        assert_eq!(
            at("https://xyz.c0.europe-west3.gcp.weaviate.cloud", &[]),
            "grpc-xyz.c0.europe-west3.gcp.weaviate.cloud:443"
        );
        assert_eq!(
            at("abc.weaviate.network", &[]),
            "abc.grpc.weaviate.network:443"
        );
        // Named apart, with its port or the field's.
        assert_eq!(
            at("rest.example.com", &[(GRPC_HOST, "grpc.example.com:9443")]),
            "grpc.example.com:9443"
        );
        assert_eq!(
            at(
                "rest.example.com",
                &[(GRPC_HOST, "grpc.example.com:9443"), (GRPC_PORT, "443")]
            ),
            "grpc.example.com:443"
        );
        // Through a tunnel, the real server's name.
        assert_eq!(
            at("127.0.0.1", &[(TUNNEL_ORIGIN_HOST, "db.example.com")]),
            "db.example.com:50051"
        );
        let e = address(&cfg("x", &[(GRPC_PORT, "nope")])).unwrap_err();
        assert!(e.to_string().contains("puerto gRPC"), "{e}");
    }

    #[test]
    fn grpc_web_frames_and_their_status() {
        assert_eq!(web_frame(b"ab"), [0, 0, 0, 0, 2, b'a', b'b']);
        // A message, then the trailers.
        let mut body = web_frame(b"xyz");
        let trailers = b"grpc-status:0\r\ngrpc-message:\r\n";
        body.push(0x80);
        body.extend_from_slice(&(trailers.len() as u32).to_be_bytes());
        body.extend_from_slice(trailers);
        assert_eq!(
            web_answer(&[], &body),
            Some((Some(b"xyz".to_vec()), 0, String::new()))
        );
        // An error in the headers only, its message percent-encoded.
        let h = vec![
            ("Grpc-Status".to_string(), "2".to_string()),
            (
                "grpc-message".to_string(),
                "class %22A%22 not found".to_string(),
            ),
        ];
        assert_eq!(
            web_answer(&h, b""),
            Some((None, 2, "class \"A\" not found".into()))
        );
        // REST's own 404: not gRPC-Web.
        assert_eq!(web_answer(&[], br#"{"code":404}"#), None);
        // A frame longer than the body.
        assert_eq!(web_answer(&h, &[0, 0, 0, 0, 9, 1]), None);
    }

    #[test]
    fn statuses_say_what_happened() {
        assert!(matches!(
            status_error("Search", tonic::Code::Unauthenticated, "bad key"),
            Error::AuthFailed(_)
        ));
        let e = status_error("Aggregate", tonic::Code::Unimplemented, "unknown method");
        assert!(e.to_string().contains("Aggregate"), "{e}");
        let e = status_error(
            "Search",
            tonic::Code::Unknown,
            "class Books has multi-tenancy enabled, but request was without tenant",
        );
        assert!(e.to_string().contains("tiene tenants"), "{e}");
    }

    #[test]
    fn a_reference_to_several_collections_is_asked_once_per_request() {
        let r = |p: &str, c: &str| RefPropertiesRequest {
            reference_property: p.into(),
            target_collection: c.into(),
            ..Default::default()
        };
        let mut req = SearchRequest {
            properties: Some(PropertiesRequest {
                ref_properties: vec![r("by", "A"), r("one", "A"), r("by", "E")],
                ..Default::default()
            }),
            ..Default::default()
        };
        let extra = split_refs(&mut req);
        assert_eq!(extra, [r("by", "E")]);
        assert_eq!(
            req.properties.unwrap().ref_properties,
            [r("by", "A"), r("one", "A")]
        );
        // Merged into the same objects.
        let obj = |id: &str, refs: Vec<proto::RefPropertiesResult>| SearchResult {
            metadata: Some(proto::MetadataResult {
                id: id.into(),
                ..Default::default()
            }),
            properties: Some(proto::PropertiesResult {
                ref_props: refs,
                ..Default::default()
            }),
            ..Default::default()
        };
        let editor = proto::RefPropertiesResult {
            prop_name: "by".into(),
            ..Default::default()
        };
        let mut reply = SearchReply {
            results: vec![obj("1", vec![]), obj("2", vec![])],
            ..Default::default()
        };
        assert_eq!(result_ids(&reply), ["1", "2"]);
        merge_refs(
            &mut reply,
            &SearchReply {
                results: vec![obj("2", vec![editor.clone()])],
                ..Default::default()
            },
        );
        assert!(reply.results[0]
            .properties
            .as_ref()
            .unwrap()
            .ref_props
            .is_empty());
        assert_eq!(
            reply.results[1].properties.as_ref().unwrap().ref_props,
            [editor]
        );
    }
}
