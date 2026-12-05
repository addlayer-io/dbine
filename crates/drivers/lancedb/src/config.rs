//! The connection form and what it opens: a local directory of Lance
//! tables, an object-store URI (`s3://`, `gs://`, `az://`…), or LanceDB
//! Cloud / Enterprise (`db://<database>`, with an API key and a region).

use dbine_driver::{ConnectionConfig, Error, Field, FieldKind, Result};
use std::time::Duration;

/// Where a connection points.
#[derive(Debug, Clone, PartialEq)]
pub enum Place {
    /// A directory on this computer.
    Local,
    /// A bucket or container path Lance reads through its object store.
    ObjectStore,
    /// LanceDB Cloud or Enterprise.
    Remote,
}

pub fn place(uri: &str) -> Place {
    let scheme = uri.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match scheme.as_deref() {
        None | Some("file") => Place::Local,
        Some("db") => Place::Remote,
        Some(_) => Place::ObjectStore,
    }
}

pub fn fields() -> Vec<Field> {
    vec![
        // The picker chooses a folder; a URI is typed.
        Field::file("Carpeta o URI de la base")
            .directory()
            .placeholder("/ruta/a/mi-base, s3://bucket/ruta o db://mi-base")
            .help("Una carpeta con tablas Lance (se crea si no existe), una URI de almacenamiento (s3://, gs://, az://) o LanceDB Cloud / Enterprise (db://<base>)."),
        Field::new("api_key", "Clave de API", FieldKind::Password)
            .secret()
            .help("LanceDB Cloud o Enterprise (db://…). Vacía para una carpeta o un bucket."),
        Field::new("region", "Región", FieldKind::Text)
            .placeholder("us-east-1")
            .help("LanceDB Cloud: la región de la base. Vacía: us-east-1."),
        Field::new("host_override", "URL del servidor (Enterprise)", FieldKind::Text)
            .placeholder("https://lancedb.miempresa.com")
            .help("LanceDB Enterprise: la URL de su API. Vacía para LanceDB Cloud."),
        Field::new("sql_host_override", "Servidor SQL (Enterprise)", FieldKind::Text)
            .placeholder("grpc+tls://lancedb.miempresa.com:10025")
            .help("LanceDB Enterprise: su punto Flight SQL. Con él, las consultas corren en el servidor; sin él, DBine las planifica con DataFusion sobre las tablas."),
        Field::new("storage_options", "Opciones de almacenamiento", FieldKind::Textarea)
            .secret()
            .placeholder("aws_access_key_id=…\naws_secret_access_key=…\naws_region=us-east-1")
            .help("Una por línea, clave=valor, como las toma LanceDB (aws_*, google_*, azure_*, allow_http…). Vacío para una carpeta local o las credenciales del entorno."),
        Field::tls_cacert(),
        Field::read_only(),
    ]
}

/// The URI the form gives, `~` expanded for a local path.
pub fn uri(cfg: &ConnectionConfig) -> Result<String> {
    let raw = cfg.host.trim();
    if raw.is_empty() {
        return Err(Error::Connect(
            "Falta la carpeta o la URI de la base.".into(),
        ));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            return Ok(std::path::Path::new(&home)
                .join(rest)
                .to_string_lossy()
                .into_owned());
        }
    }
    Ok(raw.to_string())
}

/// `key=value` lines (or one JSON object) as LanceDB's storage options.
pub fn storage_options(text: &str) -> Result<Vec<(String, String)>> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(Vec::new());
    }
    if t.starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(t).map_err(|e| {
            Error::Connect(format!("Opciones de almacenamiento: JSON no válido ({e})"))
        })?;
        let obj = v.as_object().ok_or_else(|| {
            Error::Connect("Opciones de almacenamiento: se esperaba un objeto JSON".into())
        })?;
        return Ok(obj
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    v.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()),
                )
            })
            .collect());
    }
    let mut out = Vec::new();
    for line in t.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (k, v) = line.split_once('=').ok_or_else(|| {
            // Never echo the line: it may hold a secret.
            Error::Connect("Opciones de almacenamiento: cada línea es clave=valor".into())
        })?;
        out.push((k.trim().to_string(), v.trim().to_string()));
    }
    Ok(out)
}

/// The connection, opened (LanceDB opens lazily: listing the tables proves
/// it works) within 20 seconds.
pub async fn open(cfg: &ConnectionConfig) -> Result<(lancedb::Connection, Place, String)> {
    let uri = uri(cfg)?;
    let place = place(&uri);
    let mut b = lancedb::connect(&uri);
    for (k, v) in storage_options(cfg.option("storage_options").unwrap_or_default())? {
        b = b.storage_option(k, v);
    }
    if place == Place::Remote {
        let key = cfg.option("api_key").unwrap_or_default().trim().to_string();
        if key.is_empty() {
            return Err(Error::AuthFailed(
                "LanceDB Cloud y Enterprise piden la clave de API.".into(),
            ));
        }
        b = b.api_key(&key);
        let region = cfg
            .option("region")
            .map(str::trim)
            .filter(|r| !r.is_empty());
        b = b.region(region.unwrap_or("us-east-1"));
        if let Some(h) = cfg
            .option("host_override")
            .map(str::trim)
            .filter(|h| !h.is_empty())
        {
            b = b.host_override(h);
        }
        if let Some(h) = cfg
            .option("sql_host_override")
            .map(str::trim)
            .filter(|h| !h.is_empty())
        {
            b = b.sql_host_override(h);
        }
        let mut client = lancedb::remote::ClientConfig::default();
        client.timeout_config.connect_timeout = Some(Duration::from_secs(20));
        if let Some(ca) = cfg
            .option("cacert")
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            client.tls_config = Some(lancedb::remote::TlsConfig {
                ssl_ca_cert: Some(ca.to_string()),
                ..Default::default()
            });
        }
        b = b.client_config(client);
    } else {
        // Every read sees what another tab or program committed.
        b = b.read_consistency_interval(Duration::ZERO);
    }
    let open = async {
        let db = b.execute().await.map_err(connect_err)?;
        db.table_names().execute().await.map_err(connect_err)?;
        Ok::<_, Error>(db)
    };
    let db = tokio::time::timeout(Duration::from_secs(20), open)
        .await
        .map_err(|_| Error::Connect(format!("LanceDB no respondió en 20 segundos: {uri}")))??;
    Ok((db, place, uri))
}

fn connect_err(e: lancedb::Error) -> Error {
    let text = e.to_string();
    let low = text.to_ascii_lowercase();
    if low.contains("401")
        || low.contains("403")
        || low.contains("unauthorized")
        || low.contains("api key")
    {
        Error::AuthFailed(text)
    } else {
        Error::Connect(text)
    }
}

/// The LanceDB client's version (its own user agent carries it).
pub fn client_version() -> String {
    let agent = lancedb::remote::ClientConfig::default().user_agent;
    agent.rsplit('/').next().unwrap_or("").to_string()
}

/// What `server_version` says: the client's version (LanceDB's own user
/// agent carries it) and the Lance file format new tables are written in.
pub fn version_text(place: &Place) -> String {
    let client = client_version();
    let format = lancedb::connection::LanceFileVersion::default().to_string();
    match place {
        Place::Remote => format!("LanceDB Cloud / Enterprise (cliente {client})"),
        _ => format!("LanceDB {client} · formato Lance {format}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_field_picks_a_folder() {
        let f = &fields()[0];
        assert_eq!(f.key, "host");
        assert!(matches!(f.kind, FieldKind::File) && f.directory && f.required);
    }

    #[test]
    fn places_by_scheme() {
        assert_eq!(place("/data/lance"), Place::Local);
        assert_eq!(place("C:\\data\\lance"), Place::Local);
        assert_eq!(place("file:///data"), Place::Local);
        assert_eq!(place("s3://bucket/db"), Place::ObjectStore);
        assert_eq!(place("gs://bucket/db"), Place::ObjectStore);
        assert_eq!(place("az://container/db"), Place::ObjectStore);
        assert_eq!(place("db://my-db"), Place::Remote);
    }

    /// Every object store the form offers is built in: the Cargo features
    /// that bring S3, GCS and Azure come from lance as well as lancedb, and
    /// dropping one of them must fail here, not on a user's bucket.
    #[test]
    fn the_object_stores_the_form_offers_are_built_in() {
        let stores = lance::io::ObjectStoreRegistry::default();
        for scheme in ["s3", "gs", "az", "abfss"] {
            assert!(stores.get_provider(scheme).is_some(), "{scheme}://");
        }
    }

    #[test]
    fn storage_options_take_lines_or_json() {
        assert_eq!(
            storage_options("aws_region = us-east-1\n# a note\n\nallow_http=true").unwrap(),
            vec![
                ("aws_region".to_string(), "us-east-1".to_string()),
                ("allow_http".to_string(), "true".to_string())
            ]
        );
        assert_eq!(
            storage_options(r#"{"aws_region": "eu-west-1", "timeout": 30}"#).unwrap(),
            vec![
                ("aws_region".to_string(), "eu-west-1".to_string()),
                ("timeout".to_string(), "30".to_string())
            ]
        );
        assert!(storage_options("").unwrap().is_empty());
        // A bad line doesn't echo itself: it may be a secret.
        let e = storage_options("aws_secret_access_key xyz")
            .unwrap_err()
            .to_string();
        assert!(!e.contains("xyz"), "{e}");
    }

    #[test]
    fn the_version_names_the_client_and_the_format() {
        let v = version_text(&Place::Local);
        assert!(v.starts_with("LanceDB 0."), "{v}");
        assert!(v.contains("formato Lance 2."), "{v}");
    }
}
