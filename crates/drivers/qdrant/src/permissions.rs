//! What the connection's key may do (`Session::permissions`).
//!
//! Qdrant has three kinds of key: the admin key (`service.api_key`, manage
//! access), the read-only key (`service.read_only_api_key`) and, with
//! `jwt_rbac`, JWTs signed with the admin key whose `access` claim is `m`
//! (manage), `r` (read everything) or a list of collections with `r` or
//! `rw`. Without a key the server asks for none: everything is allowed.
//!
//! Nothing is written to find out: `GET /profiler/slow_requests` needs
//! manage access, so its answer tells the admin key (200) from the rest
//! (403). A JWT's claims say the rest: a key with `rw` on some collection
//! may snapshot that collection. Backups need manage access (a full
//! snapshot) or `rw` on the collection; restoring and the profiler need
//! manage. Qdrant has no databases, sessions or users to manage: those
//! stay unknown.

use dbine_driver::{Access, Permissions};
use dbine_driver_elasticsearch::json::J;

/// The connection's credential, as far as the driver can tell.
#[derive(Debug, Clone, PartialEq)]
pub enum Credential {
    /// No key: the server asks for none.
    None,
    /// An API key: the admin key or the read-only one.
    Key,
    /// A JWT and what its `access` claim grants.
    Jwt(TokenAccess),
}

/// A JWT's `access` claim.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenAccess {
    /// `m`, or no claim.
    Manage,
    /// `r`.
    Read,
    /// `[{"collection": …, "access": "r" | "rw"}]`.
    Collections(Vec<(String, String)>),
    /// A claim this driver doesn't know.
    Other,
}

/// What `key` is: nothing, a JWT (its payload read, not verified: the
/// server already accepted it) or a plain key.
pub fn credential(key: Option<&str>) -> Credential {
    use base64::Engine;
    let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
        return Credential::None;
    };
    let parts: Vec<&str> = key.split('.').collect();
    let claims = (parts.len() == 3)
        .then(|| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(parts[1].trim_end_matches('='))
                .ok()
        })
        .flatten()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| J::parse(&text).ok())
        .filter(|j| matches!(j, J::Obj(_)));
    let Some(claims) = claims else {
        return Credential::Key;
    };
    Credential::Jwt(match claims.get("access") {
        None | Some(J::Null) => TokenAccess::Manage,
        Some(J::Str(a)) if a == "m" => TokenAccess::Manage,
        Some(J::Str(a)) if a == "r" => TokenAccess::Read,
        Some(J::Arr(list)) => TokenAccess::Collections(
            list.iter()
                .filter_map(|e| {
                    Some((
                        e.get("collection")?.as_str()?.to_string(),
                        e.get("access")?.as_str()?.to_string(),
                    ))
                })
                .collect(),
        ),
        Some(_) => TokenAccess::Other,
    })
}

const MANAGE: &str = "la clave de administración (service.api_key) o un JWT con access «m»";
const SNAPSHOT: &str = "la clave de administración (service.api_key), o un JWT con access «m» o «rw» sobre la colección";

/// The permissions, from the credential and the answer to the manage probe
/// (`None`: it couldn't be asked; a 404: a server older than the probe).
pub fn from(credential: &Credential, manage_probe: Option<u16>) -> Permissions {
    let all = |access: Access| Permissions {
        backup: access.clone(),
        restore: access.clone(),
        profiler: access,
        ..Default::default()
    };
    let manage = match (credential, manage_probe) {
        (Credential::None, _) => Some(true),
        (_, Some(s)) if (200..300).contains(&s) => Some(true),
        (_, Some(401 | 403)) => Some(false),
        (Credential::Jwt(TokenAccess::Manage), _) => Some(true),
        (Credential::Jwt(TokenAccess::Read | TokenAccess::Collections(_)), _) => Some(false),
        _ => None,
    };
    match manage {
        Some(true) => all(Access::Allowed),
        None => Permissions::default(),
        Some(false) => {
            let rw = matches!(
                credential,
                Credential::Jwt(TokenAccess::Collections(list)) if list.iter().any(|(_, a)| a == "rw")
            );
            Permissions {
                backup: Access::check(rw, SNAPSHOT),
                ..all(Access::check(false, MANAGE))
            }
        }
    }
}

impl crate::QdrantSession {
    pub(crate) async fn key_permissions(&self) -> dbine_driver::Result<Permissions> {
        let probe = match self.credential {
            Credential::None => None,
            _ => {
                // A read that needs manage access: nothing is written.
                let rb = self
                    .client
                    .get(format!("{}/profiler/slow_requests?limit=1", self.base))
                    .timeout(std::time::Duration::from_secs(20));
                dbine_driver_elasticsearch::http::send(rb)
                    .await
                    .ok()
                    .map(|(status, _)| status)
            }
        };
        Ok(from(&self.credential, probe))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn jwt(payload: &str) -> String {
        let enc = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
        format!(
            "{}.{}.c2lnbmF0dXJl",
            enc(r#"{"alg":"HS256","typ":"JWT"}"#),
            enc(payload)
        )
    }

    #[test]
    fn what_a_key_is() {
        assert_eq!(credential(None), Credential::None);
        assert_eq!(credential(Some("")), Credential::None);
        assert_eq!(credential(Some("test-key-123")), Credential::Key);
        // Dots alone don't make a JWT.
        assert_eq!(credential(Some("a.b.c")), Credential::Key);
        assert_eq!(
            credential(Some(&jwt(r#"{"exp":1}"#))),
            Credential::Jwt(TokenAccess::Manage)
        );
        assert_eq!(
            credential(Some(&jwt(r#"{"access":"m"}"#))),
            Credential::Jwt(TokenAccess::Manage)
        );
        assert_eq!(
            credential(Some(&jwt(r#"{"access":"r"}"#))),
            Credential::Jwt(TokenAccess::Read)
        );
        assert_eq!(
            credential(Some(&jwt(
                r#"{"access":[{"collection":"a","access":"rw"},{"collection":"b","access":"r"}]}"#
            ))),
            Credential::Jwt(TokenAccess::Collections(vec![
                ("a".into(), "rw".into()),
                ("b".into(), "r".into())
            ]))
        );
        assert_eq!(
            credential(Some(&jwt(r#"{"access":"x"}"#))),
            Credential::Jwt(TokenAccess::Other)
        );
    }

    #[test]
    fn permissions_by_key() {
        // No key, or the admin key.
        for p in [
            from(&Credential::None, None),
            from(&Credential::Key, Some(200)),
            from(&Credential::Jwt(TokenAccess::Read), Some(200)),
        ] {
            assert_eq!(
                (p.backup, p.restore, p.profiler),
                (Access::Allowed, Access::Allowed, Access::Allowed)
            );
            assert_eq!(p.create_database, Access::Unknown);
            assert_eq!(p.manage_security, Access::Unknown);
            assert_eq!(p.kill_session, Access::Unknown);
        }
        // The read-only key.
        let p = from(&Credential::Key, Some(403));
        assert!(p.backup.is_denied() && p.restore.is_denied() && p.profiler.is_denied());
        // A server without the probe: a plain key can't be told.
        let p = from(&Credential::Key, Some(404));
        assert_eq!((p.backup, p.restore), (Access::Unknown, Access::Unknown));
        assert_eq!(from(&Credential::Key, None).backup, Access::Unknown);
        // A JWT says it, probe or not.
        let p = from(&Credential::Jwt(TokenAccess::Manage), Some(404));
        assert_eq!(p.restore, Access::Allowed);
        let p = from(&Credential::Jwt(TokenAccess::Read), Some(403));
        assert!(p.backup.is_denied() && p.restore.is_denied());
        // Read-write on a collection: its snapshots, not a restore.
        let rw = Credential::Jwt(TokenAccess::Collections(vec![("a".into(), "rw".into())]));
        let p = from(&rw, Some(403));
        assert_eq!(p.backup, Access::Allowed);
        assert!(p.restore.is_denied() && p.profiler.is_denied());
        let ro = Credential::Jwt(TokenAccess::Collections(vec![("a".into(), "r".into())]));
        assert!(from(&ro, Some(403)).backup.is_denied());
        // What's denied says what's missing.
        match from(&Credential::Key, Some(403)).restore {
            Access::Denied { missing } => assert!(missing.contains("api_key"), "{missing}"),
            other => panic!("{other:?}"),
        }
    }
}
