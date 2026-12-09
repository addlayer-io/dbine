//! The connection to `ahnlich-db`: one gRPC channel (plain, or TLS verified
//! against the system's and the web's roots plus the connection's CA file),
//! the `authorization: Bearer <user>:<api key>` header a server started
//! with `--enable-auth` asks for, and each call of its DB service
//! (`services.db_service.DBService`).

use crate::proto::db::{query as q, server as s};
use crate::proto::shared::cluster::{ClusterInfoQuery, ClusterInfoResponse};
use dbine_driver::{ConnectionConfig, Error, Field, Result, TlsLevel, TlsRole};
use std::time::Duration;
use tonic::codegen::http::uri::PathAndQuery;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint};

/// The gRPC service of `ahnlich-db`…
const SERVICE: &str = "/services.db_service.DBService/";
/// …and of the AI proxy, `ahnlich-ai`.
const AI_SERVICE: &str = "/services.ai_service.AIService/";

/// The largest answer read (tonic's own limit is 4 MB: a page of large
/// vectors goes past it).
const MAX_ANSWER: usize = 512 * 1024 * 1024;

#[derive(Clone)]
pub struct Client {
    channel: Channel,
    auth: Option<MetadataValue<Ascii>>,
    service: &'static str,
}

/// The TLS settings the connection asks for, `None` for plaintext. tonic
/// verifies the certificate for the server's name against the system's and
/// the web's roots plus the CA file; it can't skip the check.
pub fn tls_config(cfg: &ConnectionConfig, fields: &[Field]) -> Result<Option<ClientTlsConfig>> {
    if cfg.tls_level(fields) == Some(TlsLevel::Off) {
        return Ok(None);
    }
    // The one the app and the driver host install; already there, it stays.
    #[allow(deprecated)] // ring, as dbine-tls::provider explains
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut tls = ClientTlsConfig::new()
        .with_native_roots()
        .with_webpki_roots()
        .domain_name(split_host(cfg.tls_server_name()).0);
    let ca = fields
        .iter()
        .filter(|f| matches!(f.tls, Some(TlsRole::CaFile { .. })))
        .find_map(|f| cfg.tls_value(f))
        .filter(|p| !p.trim().is_empty());
    if let Some(path) = ca {
        let pem = std::fs::read(path).map_err(|e| {
            Error::Connect(format!(
                "no se pudo leer el certificado de CA «{path}»: {e}"
            ))
        })?;
        tls = tls.ca_certificate(Certificate::from_pem(pem));
    }
    Ok(Some(tls))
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

/// A channel that didn't open, with its reasons, classified.
fn connect_error(url: &str, e: &tonic::transport::Error) -> Error {
    let text = chain(e);
    let mut f = dbine_driver::ConnectFailure::from_error(e);
    f.message = format!("{url}: {text}");
    Error::connect_failed(f)
}

/// The server's refusal as DBine's error: its own message, passed through.
pub fn status_error(st: tonic::Status) -> Error {
    use tonic::Code;
    let message = st.message().trim().to_string();
    let message = if message.is_empty() {
        format!("{:?}", st.code())
    } else {
        message
    };
    match st.code() {
        Code::Unauthenticated | Code::PermissionDenied => Error::AuthFailed(message),
        Code::Unavailable => Error::Connect(message),
        Code::Cancelled => Error::Cancelled,
        _ => Error::Query(message),
    }
}

/// A host as typed (`name`, `name:port`, `[v6]:port`, `http://name/`): its
/// name (an IPv6 address without brackets) and its port, if it names one.
pub fn split_host(raw: &str) -> (String, Option<u16>) {
    let h = raw.trim();
    let h = h
        .strip_prefix("http://")
        .or_else(|| h.strip_prefix("https://"))
        .unwrap_or(h);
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

/// The endpoint's URL: the host's own port, else the connection's.
pub fn url(cfg: &ConnectionConfig, default_port: u16, tls: bool) -> String {
    let (name, port) = split_host(&cfg.host);
    let name = if name.is_empty() {
        "localhost".to_string()
    } else {
        name
    };
    let scheme = if tls { "https" } else { "http" };
    let port = port.unwrap_or_else(|| cfg.port_or(default_port));
    if name.contains(':') {
        format!("{scheme}://[{name}]:{port}")
    } else {
        format!("{scheme}://{name}:{port}")
    }
}

impl Client {
    /// Opens the channel (20 s at most).
    pub async fn connect(
        cfg: &ConnectionConfig,
        fields: &[Field],
        default_port: u16,
    ) -> Result<Client> {
        let tls = tls_config(cfg, fields)?;
        let url = url(cfg, default_port, tls.is_some());
        let mut ep = Endpoint::from_shared(url.clone())
            .map_err(Error::connect)?
            .connect_timeout(Duration::from_secs(15))
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .http2_keep_alive_interval(Duration::from_secs(30));
        if let Some(tls) = tls {
            ep = ep
                .tls_config(tls)
                .map_err(|e| Error::Connect(format!("{url}: {}", chain(&e))))?;
        }
        let channel = tokio::time::timeout(Duration::from_secs(20), ep.connect())
            .await
            .map_err(|_| Error::Connect(format!("{url}: tiempo de espera agotado")))?
            .map_err(|e| connect_error(&url, &e))?;
        let auth = match cfg
            .username
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            Some(user) => {
                let value = format!("Bearer {user}:{}", cfg.password_or_empty());
                Some(value.parse::<MetadataValue<Ascii>>().map_err(|_| {
                    Error::Connect(
                        "el usuario y la clave de API solo pueden tener caracteres ASCII visibles"
                            .into(),
                    )
                })?)
            }
            None => None,
        };
        Ok(Client {
            channel,
            auth,
            service: SERVICE,
        })
    }

    /// The same connection, calling the AI proxy's service.
    pub fn for_ai(mut self) -> Client {
        self.service = AI_SERVICE;
        self
    }

    /// One unary call of the DB service.
    pub async fn call<Req, Resp>(&self, method: &str, req: Req) -> Result<Resp>
    where
        Req: prost::Message + Send + Sync + 'static,
        Resp: prost::Message + Default + Send + Sync + 'static,
    {
        let mut grpc =
            tonic::client::Grpc::new(self.channel.clone()).max_decoding_message_size(MAX_ANSWER);
        grpc.ready()
            .await
            .map_err(|e| Error::Connect(format!("el servidor no está disponible: {e}")))?;
        let mut request = tonic::Request::new(req);
        if let Some(a) = &self.auth {
            request.metadata_mut().insert("authorization", a.clone());
        }
        let path = PathAndQuery::try_from(format!("{}{method}", self.service))
            .map_err(|e| Error::Query(e.to_string()))?;
        let codec = tonic_prost::ProstCodec::<Req, Resp>::default();
        grpc.unary(request, path, codec)
            .await
            .map(tonic::Response::into_inner)
            .map_err(status_error)
    }

    pub async fn info_server(&self) -> Result<s::InfoServer> {
        self.call("InfoServer", q::InfoServer {}).await
    }

    pub async fn ping(&self) -> Result<s::Pong> {
        self.call("Ping", q::Ping {}).await
    }

    pub async fn list_clients(&self) -> Result<s::ClientList> {
        self.call("ListClients", q::ListClients {}).await
    }

    /// The cluster's nodes; a standalone server answers with itself.
    pub async fn cluster_info(&self) -> Result<ClusterInfoResponse> {
        self.call("ClusterInfo", ClusterInfoQuery {}).await
    }

    pub async fn list_stores(&self, schema: Option<&str>) -> Result<s::StoreList> {
        self.call(
            "ListStores",
            q::ListStores {
                schema: schema.map(str::to_string),
            },
        )
        .await
    }

    pub async fn get_store(&self, store: &str, schema: Option<&str>) -> Result<s::StoreInfo> {
        self.call(
            "GetStore",
            q::GetStore {
                store: store.to_string(),
                schema: schema.map(str::to_string),
            },
        )
        .await
    }

    pub async fn list_entries(&self, req: q::ListStoreEntries) -> Result<s::ListStoreEntries> {
        self.call("ListStoreEntries", req).await
    }

    pub async fn get_key(&self, req: q::GetKey) -> Result<s::Get> {
        self.call("GetKey", req).await
    }

    pub async fn set(&self, req: q::Set) -> Result<s::Set> {
        self.call("Set", req).await
    }

    pub async fn del_key(&self, req: q::DelKey) -> Result<s::Del> {
        self.call("DelKey", req).await
    }

    pub async fn clear_store(&self, req: q::ClearStore) -> Result<s::Del> {
        self.call("ClearStore", req).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(host: &str, port: Option<u16>) -> ConnectionConfig {
        ConnectionConfig {
            driver: "ahnlich".into(),
            host: host.into(),
            port: port.unwrap_or(0),
            ..Default::default()
        }
    }

    #[test]
    fn the_endpoint_url() {
        assert_eq!(url(&cfg("", None), 1369, false), "http://localhost:1369");
        assert_eq!(
            url(&cfg("db.example.com", Some(25080)), 1369, true),
            "https://db.example.com:25080"
        );
        assert_eq!(
            url(&cfg("10.0.0.1:1500", None), 1369, false),
            "http://10.0.0.1:1500"
        );
        assert_eq!(
            url(&cfg("http://x.local/", None), 1369, false),
            "http://x.local:1369"
        );
        assert_eq!(url(&cfg("::1", None), 1369, false), "http://[::1]:1369");
        assert_eq!(url(&cfg("[::1]:9", None), 1369, false), "http://[::1]:9");
        // The certificate's name: the host alone.
        assert_eq!(
            split_host("127.0.0.1:25082"),
            ("127.0.0.1".to_string(), Some(25082))
        );
        assert_eq!(
            split_host("https://db.example.com/"),
            ("db.example.com".to_string(), None)
        );
        assert_eq!(split_host("[fe80::1]:7"), ("fe80::1".to_string(), Some(7)));
        assert_eq!(split_host("fe80::1"), ("fe80::1".to_string(), None));
    }

    #[test]
    fn the_server_s_refusals() {
        use tonic::{Code, Status};
        assert!(matches!(
            status_error(Status::new(Code::Unauthenticated, "Missing authorization header")),
            Error::AuthFailed(m) if m == "Missing authorization header"
        ));
        assert!(matches!(
            status_error(Status::new(Code::NotFound, "Store \"x\" not found")),
            Error::Query(m) if m == "Store \"x\" not found"
        ));
        assert!(matches!(
            status_error(Status::new(Code::Unavailable, "")),
            Error::Connect(_)
        ));
    }
}
