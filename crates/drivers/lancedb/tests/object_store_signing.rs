//! The RSA signatures that sign in to an object store: a Google service
//! account's (gs://) and an Azure client certificate's (az://, abfss://).
//! `reqsign` makes them, in the copies DBine patches to use `rsa` 0.10
//! (vendor/reqsign-core/PATCHES.md). No network: the token endpoint is a mock.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::signature::{UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use bytes::Bytes;
use reqsign_core::{Context, FileRead, HttpSend, ProvideCredential, SignRequest, StaticEnv};
use rsa::pkcs1::EncodeRsaPublicKey;
use rsa::pkcs8::{EncodePrivateKey, LineEnding};

/// The key of RFC 7515's appendix A.2, public in the RFC: its two primes.
const P: &str = "4BzEEOtIpmVdVEZNCqS7baC4crd0pqnRH_5IB3jw3bcxGn6QLvnEtfdUdiYrqBdss1l58BQ3KhooKeQTa9AB0Hw_Py5PJdTJNPY8cQn7ouZ2KKDcmnPGBY5t7yLc1QlQ5xHdwW1VhvKn-nXqhJTBgIPgtldC-KDV5z-y2XDwGUc";
const Q: &str = "uQPEfgmVtjL0Uyyx88GZFF1fOunH3-7cepKmtH4pxhtCoHqpWmT8YAmZxaewHgHAjLYsp1ZSe7zFYHj7C6ul7TjeLQeZD_YwD66t62wDmpe_HlB-TnBA-njbglfIsRLtXlnDzQkv5dTltRJ11BKBBypeeF6689rjcJIDEz9RWdc";

fn key() -> rsa::PrivateKey {
    let n = |s: &str| rsa::BoxedUint::from_be_slice_vartime(&URL_SAFE_NO_PAD.decode(s).unwrap());
    rsa::PrivateKey::from_p_q(n(P), n(Q), rsa::BoxedUint::from(65537u32)).unwrap()
}

fn key_pem() -> String {
    key().to_pkcs8_pem(LineEnding::LF).unwrap().to_string()
}

/// Checked by AWS-LC, not by the crate that signed.
fn verify(message: &[u8], signature: &[u8]) {
    let public = key().to_public_key().to_pkcs1_der().unwrap();
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, public.as_bytes())
        .verify(message, signature)
        .expect("the public key verifies the signature");
}

fn verify_jwt(jwt: &str) {
    let (message, signature) = jwt.rsplit_once('.').unwrap();
    verify(
        message.as_bytes(),
        &URL_SAFE_NO_PAD.decode(signature).unwrap(),
    );
}

/// Answers every request with a token, and keeps their bodies.
#[derive(Clone, Debug, Default)]
struct TokenEndpoint(Arc<Mutex<Vec<Bytes>>>);

impl HttpSend for TokenEndpoint {
    async fn http_send(
        &self,
        req: http::Request<Bytes>,
    ) -> reqsign_core::Result<http::Response<Bytes>> {
        self.0.lock().unwrap().push(req.into_body());
        Ok(http::Response::new(Bytes::from_static(
            br#"{"access_token":"t","token_type":"Bearer","expires_in":3600}"#,
        )))
    }
}

impl TokenEndpoint {
    /// The JWT sent in `field` of the only request's form.
    fn sent(&self, field: &str) -> String {
        let bodies = self.0.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        // A JWT has no character a form escapes.
        std::str::from_utf8(&bodies[0])
            .unwrap()
            .split('&')
            .find_map(|p| p.strip_prefix(&format!("{field}=")))
            .expect(field)
            .to_string()
    }
}

#[derive(Debug)]
struct OneFile(String);

impl FileRead for OneFile {
    async fn file_read(&self, _path: &str) -> reqsign_core::Result<Vec<u8>> {
        Ok(self.0.clone().into_bytes())
    }
}

/// Byte for byte what the published reqsign-core 3.3.4 gave with `rsa` 0.9.10
/// for this key, header and claims.
#[test]
fn a_jwt_is_signed_as_before_the_patch() {
    let jwt = reqsign_core::jwt::encode_rs256_pem(
        &serde_json::json!({"alg": "RS256"}),
        &serde_json::json!({"iss": "joe"}),
        key_pem().as_bytes(),
    )
    .unwrap();
    assert_eq!(
        jwt,
        "eyJhbGciOiJSUzI1NiJ9.eyJpc3MiOiJqb2UifQ.\
         MmkBBSe6kNrfM2DSUBXPhzeIdOuIvn4dPo-43SyC5WWJ9NvmBWL6soJH0qQFhYJF\
         2qsaCOot9Pomhc9OUEk6AUbQptUPdaRlH8lURmt1Sv7AJqHQCy9Wa1pxzBnjNso5\
         p0zA73L-oYE5cMEkoACDoKyLodCC1UAS0oQZ6z_jd14aO0tLzZj-xlLmB0rxRYcX\
         ziT3dEw15NQIGV4ygcr_zkyFdnvYG0ZhkNkTEbEj6ofDp7sGFKnM1r6euOwNzlaD\
         N-9FatX1AGboAJMGXnDK4UbSDIpCyBXiTyJawZJB3fs-m-tDN_Mc6aAQHEWkRpVt\
         OQTx7Rt0DBYrbuVTt_KFIw"
    );
    verify_jwt(&jwt);
}

fn service_account() -> reqsign_google::Credential {
    reqsign_google::Credential::with_service_account(reqsign_google::ServiceAccount {
        private_key: key_pem(),
        client_email: "dbine@example.iam.gserviceaccount.com".into(),
    })
}

#[tokio::test]
async fn a_google_service_account_signs_its_token_request() {
    let endpoint = TokenEndpoint::default();
    let ctx = Context::new().with_http_send(endpoint.clone());
    let mut parts = http::Request::get("https://storage.googleapis.com/bucket/object")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    reqsign_google::RequestSigner::new("storage")
        .sign_request(&ctx, &mut parts, Some(&service_account()), None)
        .await
        .unwrap();
    assert_eq!(parts.headers["authorization"], "Bearer t");
    verify_jwt(&endpoint.sent("assertion"));
}

/// The signature of a signed URL goes in hexadecimal, 256 bytes for this key.
#[tokio::test]
async fn a_google_service_account_signs_urls() {
    let mut parts = http::Request::get("https://storage.googleapis.com/bucket/object")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    reqsign_google::RequestSigner::new("storage")
        .sign_request(
            &Context::new(),
            &mut parts,
            Some(&service_account()),
            Some(Duration::from_secs(60)),
        )
        .await
        .unwrap();
    let query = parts.uri.query().unwrap();
    let signature = query.split("X-Goog-Signature=").nth(1).unwrap();
    assert_eq!(signature.len(), 512, "{query}");
    assert!(
        signature
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b)),
        "{query}"
    );
}

#[tokio::test]
async fn an_azure_client_certificate_signs_its_assertion() {
    let endpoint = TokenEndpoint::default();
    // Only the thumbprint is taken from the certificate: any bytes do.
    let file = format!(
        "{}-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        key_pem()
    );
    let ctx = Context::new()
        .with_http_send(endpoint.clone())
        .with_file_read(OneFile(file))
        .with_env(StaticEnv {
            home_dir: None,
            envs: HashMap::from([
                ("AZURE_TENANT_ID".into(), "tenant".into()),
                ("AZURE_CLIENT_ID".into(), "client".into()),
                ("AZURE_CLIENT_CERTIFICATE_PATH".into(), "/cert.pem".into()),
            ]),
        });
    let credential = reqsign_azure_storage::ClientCertificateCredentialProvider::new()
        .provide_credential(&ctx)
        .await
        .unwrap();
    assert!(credential.is_some());
    verify_jwt(&endpoint.sent("client_assertion"));
}
