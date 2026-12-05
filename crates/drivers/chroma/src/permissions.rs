//! What the connection may do (`Session::permissions`).
//!
//! Chroma has no grants to read: its own server checks no credentials, and
//! a Chroma Cloud key reaches a tenant and some databases
//! (`/auth/identity`, shown in the database's properties) without saying
//! what it may do there. What the driver can tell, it tells without
//! writing: `indexing_status` of a collection, which Chroma's own server
//! answers as not implemented, tells that server apart (as the monitor and
//! the drops do), and a server that checks no credentials lets anyone make
//! and drop databases. Elsewhere it stays unknown and the server answers.

use crate::server::Listed;
use dbine_driver::{Access, Permissions};

/// What `indexing_status` said about the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// Not implemented: Chroma's own server.
    Local,
    /// It answered: Chroma Cloud.
    Cloud,
    /// No collection to ask about, or another error.
    Unknown,
}

pub fn from(probe: Probe) -> Permissions {
    match probe {
        Probe::Local => Permissions {
            create_database: Access::Allowed,
            drop_database: Access::Allowed,
            ..Default::default()
        },
        Probe::Cloud | Probe::Unknown => Permissions::default(),
    }
}

impl crate::ChromaSession {
    pub(crate) async fn key_permissions(
        &self,
        database: Option<&str>,
    ) -> dbine_driver::Result<Permissions> {
        let database = database.unwrap_or(&self.database);
        let path = format!("{}?limit=1", self.collections_in(database));
        let first: Option<Listed> = self
            .call("GET", &path, None)
            .await
            .ok()
            .and_then(|l| l.as_arr().and_then(|a| a.first().cloned()))
            .map(|info| Listed {
                name: String::new(),
                info,
                count: None,
            });
        let probe = match first {
            None => Probe::Unknown,
            Some(c) => match self
                .call(
                    "GET",
                    &format!(
                        "{}/{}/indexing_status",
                        self.collections_in(database),
                        c.id()
                    ),
                    None,
                )
                .await
            {
                Ok(_) => Probe::Cloud,
                Err(e) if crate::local_only(&e) => Probe::Local,
                Err(_) => Probe::Unknown,
            },
        };
        Ok(from(probe))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_probe_tells() {
        // Chroma's own server: no credentials to check.
        let p = from(Probe::Local);
        assert_eq!(p.create_database, Access::Allowed);
        assert_eq!(p.drop_database, Access::Allowed);
        // No native backups (see `Driver::backup`): nothing said of them.
        assert_eq!(p.backup, Access::Unknown);
        assert_eq!(p.restore, Access::Unknown);
        // Chroma Cloud: the key decides, and the server answers.
        let p = from(Probe::Cloud);
        assert_eq!(p.create_database, Access::Unknown);
        // Nothing to ask about: nothing is said.
        assert_eq!(from(Probe::Unknown), Permissions::default());
        // What Chroma doesn't have at all is hidden by the capabilities.
        for p in [from(Probe::Local), from(Probe::Cloud)] {
            assert_eq!(p.profiler, Access::Unknown);
            assert_eq!(p.manage_security, Access::Unknown);
            assert_eq!(p.backup, Access::Unknown);
        }
    }
}
