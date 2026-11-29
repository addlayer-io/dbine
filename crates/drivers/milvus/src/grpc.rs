//! The server's version. Milvus's REST API has no request for it; its gRPC
//! API does (`MilvusService/GetVersion`), on the same port. That one call
//! is framed by hand: an empty request message, and a response whose
//! field 2 is the version text. Credentials go as gRPC does, the token in
//! base64 in `authorization`. When it can't be read (a proxy that only
//! passes HTTP/1.1, a gateway without gRPC), the version is unknown and the
//! driver still works.

use base64::Engine;
use dbine_driver_elasticsearch::tls::HttpTls;
use std::time::Duration;

/// A varint at `b[*at..]`, moving `at` past it.
fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*at)?;
        *at += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// The version in a gRPC `GetVersionResponse` body (its 5-byte frame
/// header first).
pub fn parse_version(body: &[u8]) -> Option<String> {
    let msg = body.get(5..)?;
    let len = u32::from_be_bytes(body.get(1..5)?.try_into().ok()?) as usize;
    let msg = msg.get(..len)?;
    let mut at = 0;
    while at < msg.len() {
        let key = varint(msg, &mut at)?;
        let (field, wire) = (key >> 3, key & 7);
        match wire {
            0 => {
                varint(msg, &mut at)?;
            }
            2 => {
                let n = varint(msg, &mut at)? as usize;
                let bytes = msg.get(at..at + n)?;
                at += n;
                if field == 2 {
                    let v = String::from_utf8(bytes.to_vec()).ok()?;
                    return (!v.is_empty()).then_some(v);
                }
            }
            1 => at += 8,
            5 => at += 4,
            _ => return None,
        }
    }
    None
}

/// The server's version (`2.6.4`, `3.0-20261127-8847de5afda`), or `None`.
pub async fn version(tls: &HttpTls, base: &str, token: Option<&str>) -> Option<String> {
    let builder = reqwest::Client::builder()
        .http2_prior_knowledge()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(10));
    let client = tls.builder(builder).ok()?.build().ok()?;
    let mut rb = client
        .post(format!(
            "{base}/milvus.proto.milvus.MilvusService/GetVersion"
        ))
        .header(reqwest::header::CONTENT_TYPE, "application/grpc")
        .header(reqwest::header::TE, "trailers")
        .body(vec![0u8; 5]);
    if let Some(t) = token {
        let mut v = reqwest::header::HeaderValue::from_str(
            &base64::engine::general_purpose::STANDARD.encode(t),
        )
        .ok()?;
        v.set_sensitive(true);
        rb = rb.header(reqwest::header::AUTHORIZATION, v);
    }
    let resp = rb.send().await.ok()?;
    let body = resp.bytes().await.ok()?;
    parse_version(&body).map(|v| v.trim_start_matches('v').to_string())
}

/// The major version (`2` of `2.6.4`).
pub fn major(version: &str) -> Option<u32> {
    version.split(['.', '-']).next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_in_a_response() {
        // As Milvus 3.0 answered: an empty status, then the version.
        let mut body = vec![0, 0, 0, 0, 0x1c, 0x0a, 0x00, 0x12, 0x18];
        body.extend_from_slice(b"3.0-20261127-8847de5afda");
        assert_eq!(
            parse_version(&body).as_deref(),
            Some("3.0-20261127-8847de5afda")
        );
        // A status with a code first (field 1 with a varint inside).
        let mut body = vec![0, 0, 0, 0, 0x0b, 0x0a, 0x02, 0x08, 0x01, 0x12, 0x05];
        body.extend_from_slice(b"2.6.4");
        assert_eq!(parse_version(&body).as_deref(), Some("2.6.4"));
        // A trailers-only answer (refused): no body.
        assert_eq!(parse_version(&[]), None);
        assert_eq!(parse_version(&[0, 0, 0, 0, 2, 0x0a, 0x00]), None);
    }

    #[test]
    fn major_versions() {
        assert_eq!(major("2.6.4"), Some(2));
        assert_eq!(major("3.0-20261127-8847de5afda"), Some(3));
        assert_eq!(major("x"), None);
    }
}
