//! Metadata reads where another user could stand in for PostgreSQL's own
//! functions and operators.
//!
//! On the `search_path`, a function or operator whose arguments match a call
//! exactly wins over a built-in that needs a conversion, and runs as the
//! session's user. Reading the catalog with the path pinned to `pg_catalog`
//! stops that, but PostgreSQL then writes types and definitions with their
//! schema, so it isn't done always: before each metadata read the path's
//! schemas are searched (in a pinned read of its own) for such look-alikes
//! made by someone who is neither a superuser nor the session's user. With
//! none, the read runs as always; with any, it runs with the path pinned,
//! and the session's path is put back after it.
//!
//! The search and the read are two moments: a look-alike made right between
//! them isn't caught.

use crate::catalog::lit;
use crate::references::trusts_catalog;
use crate::session::PgSession;
use crate::Variant;
use dbine_driver::{ObjectRef, Result};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// How many look-alikes are named to the user.
const NAMED: usize = 5;

#[derive(Default)]
pub(crate) struct Shield {
    /// Metadata reads going on, one inside another. A read dropped halfway
    /// still counts itself out.
    depth: Arc<AtomicUsize>,
    /// The session's own path, while it's pinned.
    saved: Option<String>,
    /// The look-alikes the last search found.
    pub(crate) found: Vec<String>,
}

/// One read going on.
pub(crate) struct Entered(Arc<AtomicUsize>);

impl Drop for Entered {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The path while reading protected: `pg_temp` last, so it isn't searched
/// first (openGauss keeps its own order and warns).
fn own_path(v: Variant) -> &'static str {
    if v == Variant::OpenGauss {
        "pg_catalog"
    } else {
        "pg_catalog, pg_temp"
    }
}

/// Functions and operators in `schemas` (literals) named like one of
/// PostgreSQL's, that could be given the catalog's own types, and belong to
/// someone else without a superuser's powers. Run with the path pinned.
fn look_alikes_sql(schemas: &str) -> String {
    // A role whose objects can't be a way into the session's user.
    let stranger = |owner: &str| {
        format!(
            "EXISTS (SELECT 1 FROM pg_catalog.pg_roles r WHERE r.oid = {owner}
                     AND NOT r.rolsuper AND r.rolname <> current_user)"
        )
    };
    // Every argument is of a type our queries can pass: the server's, or a
    // domain (kept, to err towards protecting).
    let catalog_types = |types: &str| {
        format!(
            "NOT EXISTS (SELECT 1 FROM pg_catalog.pg_type t
                         JOIN pg_catalog.pg_namespace tn ON tn.oid = t.typnamespace
                         WHERE t.oid = ANY ({types}) AND tn.nspname <> 'pg_catalog' AND t.typtype <> 'd')"
        )
    };
    let function_types =
        "pg_catalog.string_to_array(p.proargtypes::pg_catalog.text, ' ')::pg_catalog.oid[]";
    format!(
        "SELECT x.what FROM (
            SELECT n.nspname || '.' || p.proname || '(' || pg_catalog.oidvectortypes(p.proargtypes) || ')' AS what
              FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname IN ({schemas}) AND p.pronargs > 0 AND {function_owner}
               AND EXISTS (SELECT 1 FROM pg_catalog.pg_proc b
                           JOIN pg_catalog.pg_namespace bn ON bn.oid = b.pronamespace
                           WHERE bn.nspname = 'pg_catalog' AND b.proname = p.proname)
               AND {function_arguments}
            UNION ALL
            SELECT n.nspname || '.' || o.oprname AS what
              FROM pg_catalog.pg_operator o JOIN pg_catalog.pg_namespace n ON n.oid = o.oprnamespace
              LEFT JOIN pg_catalog.pg_proc f ON f.oid = o.oprcode
             WHERE n.nspname IN ({schemas}) AND ({operator_owner} OR {code_owner})
               AND EXISTS (SELECT 1 FROM pg_catalog.pg_operator b
                           JOIN pg_catalog.pg_namespace bn ON bn.oid = b.oprnamespace
                           WHERE bn.nspname = 'pg_catalog' AND b.oprname = o.oprname)
               AND {operator_arguments}
         ) x ORDER BY 1 LIMIT {NAMED}",
        function_owner = stranger("p.proowner"),
        function_arguments = catalog_types(function_types),
        operator_owner = stranger("o.oprowner"),
        code_owner = stranger("f.proowner"),
        operator_arguments = catalog_types("ARRAY[o.oprleft, o.oprright]"),
    )
}

impl PgSession {
    /// The look-alikes on the session's path. A search that fails counts as
    /// finding some: the read then runs protected.
    async fn look_alikes(&self) -> Vec<String> {
        let search = async {
            let path = self
                .text(
                    "SELECT s::pg_catalog.text FROM pg_catalog.unnest(pg_catalog.current_schemas(false)) AS s",
                )
                .await?;
            let schemas: Vec<String> = path
                .iter()
                .filter_map(|r| r.get(0))
                .filter(|s| *s != "pg_catalog")
                .map(|s| lit(self.variant, s))
                .collect();
            if schemas.is_empty() {
                return Ok(Vec::new());
            }
            let found = self
                .catalog_text(&look_alikes_sql(&schemas.join(", ")))
                .await?;
            Ok::<_, dbine_driver::Error>(
                found
                    .iter()
                    .filter_map(|r| r.get(0).map(str::to_string))
                    .collect(),
            )
        };
        match search.await {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(
                    "{:?}: look-alikes not searched, reading protected: {e}",
                    self.variant
                );
                vec!["?".into()]
            }
        }
    }

    /// Whether the read about to start needs the protected path. Inside
    /// another one, that one already decided: `false`.
    pub(crate) async fn at_risk(&mut self) -> Result<bool> {
        if !trusts_catalog(self.variant) || self.shield.depth.load(Ordering::SeqCst) > 0 {
            return Ok(false);
        }
        // A read dropped halfway left the path pinned.
        self.unshield().await?;
        self.shield.found = self.look_alikes().await;
        Ok(!self.shield.found.is_empty())
    }

    /// Starts a metadata read: pinned if `risk` ([`Self::at_risk`]). Whatever
    /// names an object without its schema has to be resolved before.
    pub(crate) async fn enter_read(&mut self, risk: bool) -> Result<Entered> {
        if risk {
            let now = self
                .text("SELECT pg_catalog.current_setting('search_path')")
                .await?;
            let path = now
                .first()
                .and_then(|r| r.get(0))
                .unwrap_or_default()
                .to_string();
            let pin = format!(
                "SELECT pg_catalog.set_config('search_path', '{}', false)",
                own_path(self.variant)
            );
            self.shield.saved = Some(path);
            self.text(&pin).await?;
        }
        self.shield.depth.fetch_add(1, Ordering::SeqCst);
        Ok(Entered(self.shield.depth.clone()))
    }

    /// Ends a metadata read, putting the path back after the outermost one.
    pub(crate) async fn leave_read(&mut self, entered: Entered) {
        drop(entered);
        if self.shield.depth.load(Ordering::SeqCst) == 0 {
            if let Err(e) = self.unshield().await {
                // In the user's failed transaction: its rollback restores
                // the path, and the next read or run tries again.
                tracing::debug!("{:?}: search_path not restored: {e}", self.variant);
            }
        }
    }

    /// Puts the session's path back, if it's still pinned. Before anything
    /// of the user's runs.
    pub(crate) async fn unshield(&mut self) -> Result<()> {
        let Some(path) = self.shield.saved.as_deref() else {
            return Ok(());
        };
        let restore = format!(
            "SELECT pg_catalog.set_config('search_path', {}, false)",
            lit(self.variant, path)
        );
        self.text(&restore).await?;
        self.shield.saved = None;
        Ok(())
    }

    /// `obj` with the schema the session's path finds it in, which the
    /// protected path no longer would.
    pub(crate) async fn resolved(&self, obj: &ObjectRef) -> Result<ObjectRef> {
        let schema = self
            .visible_schema(&obj.kind, obj.schema.as_deref(), &obj.name)
            .await?;
        Ok(ObjectRef {
            schema: Some(schema).filter(|s| !s.is_empty()),
            ..obj.clone()
        })
    }

    /// What to tell the user while reads here run protected.
    pub(crate) fn shield_note(&self) -> Option<String> {
        if self.shield.found.is_empty() {
            return None;
        }
        Some(format!(
            "En esta base hay funciones u operadores de otro usuario que se llaman como los de PostgreSQL ({}). Para que no corran con tus permisos, DBine lee los datos de la base solo con los del servidor, y muestra tipos y definiciones con su esquema. Revisá quién los creó.",
            self.shield.found.join(", ")
        ))
    }
}
