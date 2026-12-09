//! A server's configuration, for "Comparar configuración" (docs/config-compare.md):
//! its settings, the extensions and plugins installed with their versions,
//! and the engine's version and edition ([`crate::Session::server_settings`]).
//! The app compares two of them (two servers, or a server and a saved
//! snapshot) and asks the driver for the statements that make one like the
//! other ([`crate::Driver::settings_script`]), which it opens in a query tab
//! and never runs.
//!
//! Values are the engine's own text, with the engine's unit: the app
//! normalizes them before comparing (`4096` `kB` and `4MB` are the same,
//! `on` and `true` too). A setting whose value can hold a secret
//! (`primary_conninfo`, `masterauth`…) never leaves the driver in the clear:
//! [`Setting::seal`] replaces its value with a hash, so two servers still
//! compare but nobody sees or stores it.
//!
//! On the wire every kind is a plain string (`scope`, `kind`, `unit`), so an
//! older app reads a newer host's reply.

use crate::SyncScript;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// `Setting::scope` of a setting of the whole server (instance, cluster).
pub const SCOPE_SERVER: &str = "server";
/// `Setting::scope` of a setting of one database (`ALTER DATABASE … SET`,
/// database-scoped configurations, database options).
pub const SCOPE_DATABASE: &str = "database";

/// What [`crate::Session::server_settings`] reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServerSettings {
    /// The engine's version as it reports it (`16.4`, `8.0.39`, `19.0.0.0.0`).
    pub version: String,
    /// The edition or flavour when the engine has one ("Enterprise Edition",
    /// "Developer Edition (64-bit)", "Community", "Aurora PostgreSQL").
    #[serde(default)]
    pub edition: Option<String>,
    #[serde(default)]
    pub settings: Vec<Setting>,
    #[serde(default)]
    pub extensions: Vec<Extension>,
    /// What couldn't be read and why (a view the user can't see, a cloud
    /// service that hides its configuration), shown above the comparison.
    #[serde(default)]
    pub notes: Vec<String>,
}

/// One setting.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    /// [`SCOPE_SERVER`] or [`SCOPE_DATABASE`] (then of the database asked).
    pub scope: String,
    /// The engine's group for it ("Resource Usage / Memory", "InnoDB",
    /// "advanced"), when it has one.
    #[serde(default)]
    pub category: Option<String>,
    /// Its name as the engine's statements take it (`work_mem`,
    /// `max server memory (MB)`, `innodb_buffer_pool_size`).
    pub name: String,
    /// The value in effect, as the engine shows it. `None` when it has none
    /// or it was sealed (then `hash` is set).
    #[serde(default)]
    pub value: Option<String>,
    /// [`Setting::seal`]'s hash of a secret value.
    #[serde(default)]
    pub hash: Option<String>,
    /// The engine's unit for `value` and `default`, as the engine writes it:
    /// `B`, `kB`, `8kB`, `MB`, `GB`, `ms`, `s`, `min`, `h`, `d`, `us`…
    #[serde(default)]
    pub unit: Option<String>,
    /// `bool`, `integer`, `real`, `enum`, `string` or `list` (comma-separated,
    /// order kept), when the engine says. The app compares by it.
    #[serde(default)]
    pub kind: Option<String>,
    /// The engine's built-in default, when it reports one.
    #[serde(default)]
    pub default: Option<String>,
    /// Where the value comes from, in the engine's words ("default",
    /// "configuration file", "ALTER SYSTEM", "command line", "PERSISTED",
    /// "SPFILE"…).
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// A change takes effect only after a restart (`Some(false)`: at once or
    /// on reload; `None`: the engine doesn't say).
    #[serde(default)]
    pub restart: Option<bool>,
    /// It was changed and waits for a restart to take effect.
    #[serde(default)]
    pub pending_restart: bool,
    /// It can't be changed (compiled in, reported only): compared, never
    /// scripted.
    #[serde(default)]
    pub read_only: bool,
    /// It names this host and differs on every server by nature (paths,
    /// ports, addresses, ids): hidden by default.
    #[serde(default)]
    pub host_specific: bool,
}

impl Setting {
    /// A server-wide setting with only its name and value.
    pub fn server(name: impl Into<String>, value: Option<String>) -> Self {
        Setting {
            scope: SCOPE_SERVER.into(),
            name: name.into(),
            value,
            ..Default::default()
        }
    }

    /// A setting of the database asked.
    pub fn database(name: impl Into<String>, value: Option<String>) -> Self {
        Setting {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            value,
            ..Default::default()
        }
    }

    /// Replaces a value that may hold a secret with its hash: the value and
    /// the default leave the driver only as `hash`, so two servers still
    /// compare equal or different and nothing shows or stores the secret.
    pub fn seal(&mut self) {
        self.hash = self.value.take().map(|v| seal_value(&v));
        self.default = None;
    }
}

/// The hash [`Setting::seal`] keeps: SHA-256 of the value, hex.
pub fn seal_value(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// An extension, plugin, module or component installed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Extension {
    /// [`SCOPE_SERVER`] or [`SCOPE_DATABASE`] (installed in the database asked).
    pub scope: String,
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    /// The engine's word for it: `extension`, `plugin`, `module`,
    /// `component`, `option`, `trace flag`…
    pub kind: String,
    /// Its state when the engine has one (`ACTIVE`, `DISABLED`, `TRUE`).
    #[serde(default)]
    pub status: Option<String>,
}

/// What [`crate::Driver::settings_script`] makes the target take.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingsChanges {
    /// The database the [`SCOPE_DATABASE`] changes are for.
    #[serde(default)]
    pub database: Option<String>,
    #[serde(default)]
    pub settings: Vec<SettingChange>,
    #[serde(default)]
    pub extensions: Vec<ExtensionChange>,
}

/// One setting to change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SettingChange {
    /// As in [`Setting::scope`].
    pub scope: String,
    pub name: String,
    /// The value to set, in the unit of `unit`. `None`: back to the
    /// engine's default (`RESET`, `DEFAULT`).
    #[serde(default)]
    pub value: Option<String>,
    /// `value`'s unit, as the target reports it (the app converts the
    /// source's value into the target's unit).
    #[serde(default)]
    pub unit: Option<String>,
    /// The target reports it needs a restart.
    #[serde(default)]
    pub restart: Option<bool>,
}

/// `ExtensionChange::action`: install it (the target lacks it).
pub const EXTENSION_INSTALL: &str = "install";
/// `ExtensionChange::action`: move the target's to `version`.
pub const EXTENSION_UPDATE: &str = "update";
/// `ExtensionChange::action`: remove it (only the target has it).
pub const EXTENSION_REMOVE: &str = "remove";

/// One extension to install, update or remove on the target.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExtensionChange {
    /// As in [`Extension::scope`].
    pub scope: String,
    pub name: String,
    /// As in [`Extension::kind`].
    #[serde(default)]
    pub kind: String,
    /// The source's version (`None`: the target's default one).
    #[serde(default)]
    pub version: Option<String>,
    /// [`EXTENSION_INSTALL`], [`EXTENSION_UPDATE`] or [`EXTENSION_REMOVE`];
    /// a driver warns about an action it doesn't know.
    pub action: String,
}

/// A literal in single quotes with its quotes doubled, for the scripts of
/// SQL engines.
pub fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// `text` is one well-formed double-quoted identifier (`"My Schema"`,
/// `"a""b"`): it opens and closes with `"`, holds a `"` only doubled, and
/// isn't empty or holding a NUL, which no engine takes as a name. Values
/// come from another server or a snapshot, so a value written as an
/// identifier must be exactly one: `"x"; DROP TABLE t; SELECT "y"` starts
/// and ends with `"` too. What isn't one goes as a literal instead.
pub fn quoted_ident(text: &str) -> bool {
    let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return false;
    };
    if inner.is_empty() {
        return false;
    }
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\0' || (c == '"' && chars.next() != Some('"')) {
            return false;
        }
    }
    true
}

/// `script` with each statement ended by `;` (unless it already is). The
/// app opens a settings script with its statements joined by a blank line
/// (or the driver's [`crate::Driver::script_separator`]), and the query tab
/// runs what [`crate::Driver::split_script`] cuts: on an engine whose
/// splitter cuts at `;`, statements without one would reach the server as
/// a single statement. For drivers whose statements are SQL-like and whose
/// splitter cuts at `;`; not for HTTP requests or line commands.
pub fn terminated(mut script: SyncScript) -> SyncScript {
    for s in &mut script.statements {
        s.truncate(s.trim_end().len());
        if !s.ends_with(';') {
            s.push(';');
        }
    }
    script
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sealing_keeps_only_the_hash() {
        let mut s = Setting::server("primary_conninfo", Some("host=db password=secret".into()));
        s.default = Some("".into());
        s.seal();
        assert_eq!(s.value, None);
        assert_eq!(s.default, None);
        let h = s.hash.clone().unwrap();
        assert_eq!(h.len(), 64);
        assert!(!h.contains("secret"));
        // The same value on another server hashes the same.
        assert_eq!(h, seal_value("host=db password=secret"));
        assert_ne!(h, seal_value("host=db password=other"));
    }

    #[test]
    fn a_reply_without_the_optional_fields_reads() {
        // What an older (or terse) host sends: only the required fields.
        let s: ServerSettings = serde_json::from_value(serde_json::json!({
            "version": "16.4",
            "settings": [{"scope": "server", "name": "work_mem", "value": "4096"}],
        }))
        .unwrap();
        assert_eq!(s.settings[0].unit, None);
        assert!(!s.settings[0].read_only);
        assert!(s.extensions.is_empty());
    }

    #[test]
    fn quotes_double() {
        assert_eq!(quote("it's"), "'it''s'");
    }

    #[test]
    fn only_a_whole_quoted_identifier_is_one() {
        for ok in ["\"My Schema\"", "\"$user\"", "\"a\"\"b\"", "\"\"\"\""] {
            assert!(quoted_ident(ok), "{ok}");
        }
        for bad in [
            "\"x\"; DROP TABLE t; SELECT \"y\"",
            "\"a\"b\"",
            "\"a\"\"\"b\"",
            "\"",
            "\"open",
            "close\"",
            "plain",
            "'lit'",
            "",
            // Empty, or with a NUL: no engine takes them as a name.
            "\"\"",
            "\"a\0b\"",
            "\"\0\"",
        ] {
            assert!(!quoted_ident(bad), "{bad}");
        }
    }

    #[test]
    fn every_statement_ends_with_one_semicolon() {
        let s = terminated(SyncScript {
            statements: vec![
                "ALTER SYSTEM SET \"work_mem\" = '64MB'".into(),
                "ALTER KEYSPACE app WITH durable_writes = true;".into(),
                "SELECT pg_catalog.pg_reload_conf()  \n".into(),
            ],
            warnings: vec!["w".into()],
        });
        assert_eq!(
            s.statements,
            vec![
                "ALTER SYSTEM SET \"work_mem\" = '64MB';",
                "ALTER KEYSPACE app WITH durable_writes = true;",
                "SELECT pg_catalog.pg_reload_conf();",
            ]
        );
        assert_eq!(s.warnings, vec!["w"]);
    }
}
