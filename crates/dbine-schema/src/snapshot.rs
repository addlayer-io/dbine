//! A database's schema saved to a file: `*.dbine-schema.json`, format
//! version 1.
//!
//! One side of a comparison can be a snapshot instead of a live database,
//! and a scripts folder the generator wrote carries one as
//! `model.dbine-schema.json`. The file holds the tables and code objects as
//! the comparison reads them, never data or credentials.
//!
//! It's written for git: pretty JSON with the keys in a fixed order (this
//! module's struct declaration order; it never goes through
//! `serde_json::Value`, whose key order depends on a cargo feature) and every
//! list sorted, so taking it again from an unchanged database gives the same
//! bytes. Reading is strict: the size is capped before anything is read, and
//! a file from a newer format version is refused.

use crate::compare::{CodeObject, DbModel};
use crate::scope::{ObjectKey, Pick, Scope};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

pub const FORMAT: &str = "dbine-schema";
pub const VERSION: u32 = 1;
/// The largest snapshot read.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;
pub const EXTENSION: &str = ".dbine-schema.json";
/// A scripts folder's model, at its root.
pub const FOLDER_MODEL: &str = "model.dbine-schema.json";
/// A scripts folder's run order, for people.
pub const RUN_ORDER: &str = "run-order.txt";

/// One script of a scripts folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the folder, `/`-separated.
    pub path: String,
    /// 64 lowercase hex characters: the SHA-256 of the content with any BOM
    /// stripped and CRLF turned into LF.
    pub sha256: String,
    /// The run order, from 1.
    pub order: u32,
    /// The object it creates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<ObjectKey>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub format: String,
    pub version: u32,
    pub driver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_version: Option<String>,
    pub database: String,
    #[serde(default)]
    pub schemas: Vec<String>,
    /// RFC 3339, UTC.
    pub taken_at: String,
    pub app_version: String,
    pub scope: Scope,
    /// Taken from a DBine Enterprise connection: the company's AI policy
    /// still applies.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub managed: bool,
    /// What couldn't be read when it was taken.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// A scripts folder's files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileEntry>,
    pub model: DbModel,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SnapshotError {
    TooLarge,
    NotASnapshot,
    NewerVersion(u32),
    Invalid(String),
    Io(String),
}

impl fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SnapshotError::TooLarge => write!(f, "el snapshot supera los 256 MiB"),
            SnapshotError::NotASnapshot => {
                write!(f, "el archivo no es un snapshot de esquema de DBine")
            }
            SnapshotError::NewerVersion(v) => write!(
                f,
                "el snapshot es de la versión {v} del formato y esta versión de DBine lee hasta la 1: actualizá DBine"
            ),
            SnapshotError::Invalid(d) => write!(f, "el snapshot no es válido: {d}"),
            SnapshotError::Io(e) => write!(f, "no se pudo leer el snapshot: {e}"),
        }
    }
}

impl std::error::Error for SnapshotError {}

impl Snapshot {
    /// A snapshot of a whole database: the format and version filled, the
    /// driver taken from the model, no schemas listed, the scope `all`.
    pub fn new(
        model: DbModel,
        database: impl Into<String>,
        taken_at: impl Into<String>,
        app_version: impl Into<String>,
    ) -> Snapshot {
        Snapshot {
            format: FORMAT.into(),
            version: VERSION,
            driver: model.driver.clone(),
            engine_version: None,
            database: database.into(),
            schemas: Vec::new(),
            taken_at: taken_at.into(),
            app_version: app_version.into(),
            scope: Scope::all(),
            managed: false,
            warnings: Vec::new(),
            files: Vec::new(),
            model,
        }
    }

    /// Pretty JSON and a final newline, every list sorted. The model's own
    /// scope is left out: the snapshot's is the one that counts.
    pub fn to_json(&self) -> String {
        let mut s = self.clone();
        s.model.scope = None;
        sort_model(&mut s.model);
        s.schemas.sort();
        s.schemas.dedup();
        sort_scope(&mut s.scope);
        s.files
            .sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.path.cmp(&b.path)));
        let mut out = serde_json::to_string_pretty(&s).expect("a snapshot always serializes");
        out.push('\n');
        out
    }

    pub fn from_slice(bytes: &[u8]) -> Result<Snapshot, SnapshotError> {
        parse_capped(bytes, MAX_BYTES)
    }

    /// Reads a snapshot file, refusing one above [`MAX_BYTES`]: by its
    /// length before reading, and by what it gives while reading (a file
    /// that reports no length, like procfs's, can still be endless).
    pub fn read(path: &Path) -> Result<Snapshot, SnapshotError> {
        let io = |e: std::io::Error| SnapshotError::Io(e.to_string());
        let meta = std::fs::metadata(path).map_err(io)?;
        if !meta.is_file() {
            return Err(SnapshotError::NotASnapshot);
        }
        if meta.len() > MAX_BYTES {
            return Err(SnapshotError::TooLarge);
        }
        let bytes = read_capped(std::fs::File::open(path).map_err(io)?, MAX_BYTES)?;
        Snapshot::from_slice(&bytes)
    }

    /// The model, with the snapshot's scope.
    pub fn into_model(self) -> DbModel {
        let mut m = self.model;
        m.scope = Some(self.scope);
        m
    }

    fn validate(&self) -> Result<(), String> {
        let driver_ok = |d: &str| {
            (1..=64).contains(&d.len())
                && d.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        };
        if !driver_ok(&self.driver) {
            return Err(format!("el motor «{}» no es válido", self.driver));
        }
        if self.model.driver != self.driver {
            return Err(format!(
                "el modelo es de «{}» y el snapshot de «{}»",
                self.model.driver, self.driver
            ));
        }
        if self.taken_at.trim().is_empty() {
            return Err("falta la fecha (taken_at)".into());
        }
        if self.app_version.trim().is_empty() {
            return Err("falta la versión de DBine (app_version)".into());
        }
        if self.model.tables.iter().any(|t| t.name.is_empty()) {
            return Err("hay una tabla sin nombre".into());
        }
        if self
            .model
            .objects
            .iter()
            .any(|o| o.name.is_empty() || o.kind.is_empty())
        {
            return Err("hay un objeto sin nombre".into());
        }
        let mut orders = std::collections::HashSet::new();
        let mut paths = std::collections::HashSet::new();
        for f in &self.files {
            if !relative_path_ok(&f.path) {
                return Err(format!("la ruta «{}» no es válida", f.path));
            }
            if f.sha256.len() != 64
                || !f
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return Err(format!("el hash de «{}» no es válido", f.path));
            }
            if f.order == 0 || !orders.insert(f.order) {
                return Err(format!("el orden de «{}» no es válido", f.path));
            }
            if !paths.insert(f.path.to_lowercase()) {
                return Err(format!("la ruta «{}» está repetida", f.path));
            }
        }
        Ok(())
    }
}

/// A folder-relative path: `/`-separated segments, none empty, `.` or `..`,
/// and no `\`, `:` or NUL anywhere (no absolute, drive or UNC path).
pub fn relative_path_ok(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 4096
        && !p.contains(['\\', ':', '\0'])
        && p.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

/// Tables by (schema, name); objects by (kind, schema, name); each table's
/// indexes, foreign keys and checks by name. Columns keep their order.
pub fn sort_model(model: &mut DbModel) {
    model.tables.sort_by(|a, b| {
        (a.schema.as_deref(), a.name.as_str(), a.kind.as_str()).cmp(&(
            b.schema.as_deref(),
            b.name.as_str(),
            b.kind.as_str(),
        ))
    });
    for t in &mut model.tables {
        t.indexes
            .sort_by(|a, b| (a.name.as_str(), &a.columns).cmp(&(b.name.as_str(), &b.columns)));
        t.foreign_keys.sort_by(|a, b| {
            (a.name.as_deref(), &a.columns, a.ref_table.as_str()).cmp(&(
                b.name.as_deref(),
                &b.columns,
                b.ref_table.as_str(),
            ))
        });
        t.checks.sort_by(|a, b| {
            (a.name.as_deref(), a.expression.as_str())
                .cmp(&(b.name.as_deref(), b.expression.as_str()))
        });
    }
    let key = |o: &CodeObject| (o.kind.clone(), o.schema.clone(), o.name.clone());
    model.objects.sort_by_key(key);
}

fn sort_scope(scope: &mut Scope) {
    if let Pick::Only(v) = &mut scope.schemas {
        v.sort();
        v.dedup();
    }
    if let Pick::Only(v) = &mut scope.kinds {
        v.sort();
        v.dedup();
    }
    if let Pick::Only(v) = &mut scope.objects {
        v.sort();
        v.dedup();
    }
}

/// At most `cap` bytes of `r`: one more and it's `TooLarge`, whatever its
/// length said.
fn read_capped(r: impl std::io::Read, cap: u64) -> Result<Vec<u8>, SnapshotError> {
    use std::io::Read;
    let mut bytes = Vec::new();
    r.take(cap.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| SnapshotError::Io(e.to_string()))?;
    if bytes.len() as u64 > cap {
        return Err(SnapshotError::TooLarge);
    }
    Ok(bytes)
}

fn parse_capped(bytes: &[u8], cap: u64) -> Result<Snapshot, SnapshotError> {
    if bytes.len() as u64 > cap {
        return Err(SnapshotError::TooLarge);
    }
    #[derive(Deserialize)]
    struct Header {
        #[serde(default)]
        format: Option<String>,
        #[serde(default)]
        version: Option<u64>,
    }
    let header: Header = serde_json::from_slice(bytes).map_err(|_| SnapshotError::NotASnapshot)?;
    if header.format.as_deref() != Some(FORMAT) {
        return Err(SnapshotError::NotASnapshot);
    }
    match header.version {
        Some(v) if v > u64::from(VERSION) => {
            return Err(SnapshotError::NewerVersion(
                u32::try_from(v).unwrap_or(u32::MAX),
            ))
        }
        Some(0) | None => return Err(SnapshotError::Invalid("falta la versión".into())),
        Some(_) => {}
    }
    let snap: Snapshot =
        serde_json::from_slice(bytes).map_err(|e| SnapshotError::Invalid(e.to_string()))?;
    snap.validate().map_err(SnapshotError::Invalid)?;
    Ok(snap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::{CheckDef, ColumnDef, ForeignKeyDef, IndexDef, KeyDef, TableSchema};

    fn table(schema: &str, name: &str) -> TableSchema {
        TableSchema {
            kind: "table".into(),
            schema: Some(schema.into()),
            name: name.into(),
            columns: vec![
                ColumnDef {
                    name: "id".into(),
                    data_type: "integer".into(),
                    ..Default::default()
                },
                ColumnDef {
                    name: "name".into(),
                    data_type: "text".into(),
                    nullable: true,
                    ..Default::default()
                },
            ],
            primary_key: Some(KeyDef {
                name: None,
                columns: vec!["id".into()],
            }),
            ..Default::default()
        }
    }

    fn object(kind: &str, name: &str) -> CodeObject {
        CodeObject {
            kind: kind.into(),
            schema: Some("public".into()),
            name: name.into(),
            definition: format!("-- {name}"),
        }
    }

    /// Tables ventas.b, public.z, public.a (a with two of each item, in
    /// reverse name order); objects view v2, function f, view v1.
    fn model() -> DbModel {
        let mut a = table("public", "a");
        let ix = |n: &str| IndexDef {
            name: n.into(),
            columns: vec!["name".into()],
            ..Default::default()
        };
        a.indexes = vec![ix("ix_b"), ix("ix_a")];
        let fk = |n: &str| ForeignKeyDef {
            name: Some(n.into()),
            columns: vec!["id".into()],
            ref_schema: Some("public".into()),
            ref_table: "z".into(),
            ref_columns: vec!["id".into()],
            ..Default::default()
        };
        a.foreign_keys = vec![fk("fk_b"), fk("fk_a")];
        let ck = |n: &str| CheckDef {
            name: Some(n.into()),
            expression: "id > 0".into(),
        };
        a.checks = vec![ck("ck_b"), ck("ck_a")];
        DbModel {
            driver: "postgres".into(),
            tables: vec![table("ventas", "b"), table("public", "z"), a],
            objects: vec![
                object("view", "v2"),
                object("function", "f"),
                object("view", "v1"),
            ],
            scope: None,
        }
    }

    fn shuffled(mut m: DbModel) -> DbModel {
        m.tables.reverse();
        m.objects.rotate_left(1);
        for t in &mut m.tables {
            t.indexes.reverse();
            t.foreign_keys.reverse();
            t.checks.reverse();
        }
        m
    }

    #[test]
    fn snapshot_json_is_sorted_and_stable() {
        let s = Snapshot::new(model(), "ventas", "2026-12-03T10:00:00Z", "1.9.0");
        let json = s.to_json();
        assert!(json.starts_with(
            "{\n  \"format\": \"dbine-schema\",\n  \"version\": 1,\n  \"driver\": \"postgres\","
        ));
        assert!(json.ends_with("}\n"));
        let at = |needle: &str| json.find(needle).unwrap();
        assert!(
            at("\"z\"") > at("\"a\"") && at("\"b\"") > at("\"z\""),
            "tables by schema then name"
        );
        assert!(
            at("\"ix_b\"") > at("\"ix_a\"")
                && at("\"fk_b\"") > at("\"fk_a\"")
                && at("\"ck_b\"") > at("\"ck_a\"")
        );
        assert!(
            at("\"name\": \"name\"") > at("\"name\": \"id\""),
            "columns keep their order"
        );
        assert!(
            !json.contains("\"scope\": null") && json.matches("\"scope\"").count() == 1,
            "only the snapshot's own scope"
        );
        assert_eq!(
            Snapshot::new(shuffled(model()), "ventas", "2026-12-03T10:00:00Z", "1.9.0").to_json(),
            json,
            "byte-stable"
        );
        let back = Snapshot::from_slice(json.as_bytes()).unwrap();
        assert_eq!(back.to_json(), json);
        assert_eq!(back.clone().into_model().scope, Some(Scope::all()));
    }

    #[test]
    fn snapshot_refuses_what_it_cannot_read() {
        let ok = Snapshot::new(model(), "ventas", "2026-12-03T10:00:00Z", "1.9.0");
        assert!(Snapshot::from_slice(ok.to_json().as_bytes()).is_ok());
        assert_eq!(
            Snapshot::from_slice(b"not json"),
            Err(SnapshotError::NotASnapshot)
        );
        assert_eq!(
            Snapshot::from_slice(br#"{"format":"other","version":1}"#),
            Err(SnapshotError::NotASnapshot)
        );
        let newer =
            Snapshot::from_slice(br#"{"format":"dbine-schema","version":2,"whatever":true}"#)
                .unwrap_err();
        assert_eq!(newer, SnapshotError::NewerVersion(2));
        assert!(
            newer.to_string().contains("versión 2")
                && newer.to_string().contains("actualizá DBine")
        );
        let bad = |f: &dyn Fn(&mut Snapshot)| {
            let mut s = ok.clone();
            f(&mut s);
            matches!(
                Snapshot::from_slice(s.to_json().as_bytes()),
                Err(SnapshotError::Invalid(_))
            )
        };
        assert!(bad(&|s| s.version = 0));
        assert!(bad(&|s| {
            s.driver = String::new();
            s.model.driver = String::new();
        }));
        assert!(
            bad(&|s| s.model.driver = "mysql".into()),
            "the model's driver is the snapshot's"
        );
        assert!(bad(&|s| s.driver = "Post gres".into()));
        assert!(bad(&|s| s.model.tables[0].name = String::new()));
        for p in [
            "../x.sql",
            "/etc/x.sql",
            "a\\b.sql",
            "C:/x.sql",
            "a//b.sql",
            "a/./b.sql",
            "",
        ] {
            assert!(
                bad(&|s| s.files = vec![FileEntry {
                    path: p.into(),
                    sha256: "a".repeat(64),
                    order: 1,
                    object: None
                }]),
                "{p}"
            );
        }
        assert!(bad(&|s| s.files = vec![FileEntry {
            path: "a.sql".into(),
            sha256: "XYZ".into(),
            order: 1,
            object: None
        }]));
        let f = |o| FileEntry {
            path: format!("f{o}.sql"),
            sha256: "a".repeat(64),
            order: o,
            object: None,
        };
        assert!(
            bad(&|s| s.files = vec![f(1), FileEntry { order: 1, ..f(2) }]),
            "orders are unique"
        );
        assert!(
            bad(&|s| s.files = vec![f(1), FileEntry { order: 2, ..f(1) }]),
            "paths are unique"
        );
        // A tolerant reader within one version: unknown keys are fine.
        let extra = ok.to_json().replacen("{\n", "{\n  \"later\": 1,\n", 1);
        assert!(Snapshot::from_slice(extra.as_bytes()).is_ok());
    }

    #[test]
    fn snapshot_size_is_capped_before_reading() {
        assert_eq!(parse_capped(&[b' '; 11], 10), Err(SnapshotError::TooLarge));
        // A source that reports no length and never ends (procfs): the read
        // stops one byte past the cap.
        assert_eq!(
            read_capped(std::io::repeat(b' '), 10),
            Err(SnapshotError::TooLarge)
        );
        assert_eq!(read_capped(&b"abc"[..], 3).unwrap(), b"abc");
        let p = std::env::temp_dir().join(format!(
            "dbine-snap-cap-{}.dbine-schema.json",
            std::process::id()
        ));
        // Sparse: nothing is written.
        std::fs::File::create(&p)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        let r = Snapshot::read(&p);
        std::fs::remove_file(&p).unwrap();
        assert_eq!(r, Err(SnapshotError::TooLarge));
    }
}
