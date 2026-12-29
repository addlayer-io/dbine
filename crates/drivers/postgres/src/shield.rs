//! Metadata reads where another user could stand in for PostgreSQL's own
//! functions and operators.
//!
//! On the `search_path`, a function or operator whose arguments match a call
//! exactly wins over a built-in that needs a conversion, and runs as the
//! session's user. Reading the catalog with the path pinned to `pg_catalog`
//! stops that, but PostgreSQL then writes types and definitions with their
//! schema, so it isn't done always: before anything DBine runs of its own
//! (never the user's statements) the path's schemas are searched, in a pinned
//! read of its own, for such look-alikes made by someone who is neither a
//! superuser nor the session's user. With none, it runs as always; with any,
//! it runs with the path pinned, and the session's path is put back after it.
//!
//! The search comes before the work, which may send several queries, and a
//! look-alike could be made in between. So a metadata read never depends on
//! it alone: with none found, each of its queries opens a cursor with the
//! path pinned, which is when the server picks every function and operator,
//! and fetches it with the session's own, which is how types and definitions
//! are written ([`guarded`]). What reads or writes the user's data (copies,
//! compares, clones, writes, jobs run) still trusts the search: a cursor would take
//! the server's parallel plans away, and a table's triggers may need the
//! session's path.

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
    /// The metadata read going on sends its queries [`guarded`].
    own: Option<Own>,
}

/// The session's settings a [`guarded`] query changes, as literals.
struct Own {
    path: String,
    fraction: String,
}

/// `sql`, one query, with its functions and operators picked by the pinned
/// path and its result written by the session's own. The cursor plans for
/// all its rows, not for the first ones. All in one message: it's a
/// transaction of its own, or part of the user's, and a future dropped
/// halfway leaves nothing changed.
fn guarded(v: Variant, sql: &str, own: &Own) -> String {
    format!(
        "SET LOCAL search_path TO {pin};
SET LOCAL cursor_tuple_fraction TO 1;
DECLARE dbine_read NO SCROLL CURSOR FOR {sql}
;
SELECT pg_catalog.set_config('search_path', {path}, true), pg_catalog.set_config('cursor_tuple_fraction', {fraction}, true);
FETCH ALL FROM dbine_read;
CLOSE dbine_read",
        pin = own_path(v),
        path = own.path,
        fraction = own.fraction,
    )
}

/// The statement of [`guarded`] with the rows.
pub(crate) const GUARDED_ROWS: usize = 4;

/// Whether `sql` can go in a cursor: one query.
fn is_query(sql: &str) -> bool {
    let units = dbine_driver::sql::split_script(sql, &crate::script::DIALECT);
    let [one] = units.as_slice() else {
        return false;
    };
    let text = dbine_driver::sql::strip_comments(&one.text, &crate::script::DIALECT, false);
    let word: String = text
        .trim_start_matches(|c: char| c.is_whitespace() || c == '(')
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    ["select", "with", "values"]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w))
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
/// PostgreSQL's (or like its `pg_` functions, which a query may name for a
/// newer server) that belong to someone else without a superuser's powers.
/// Whatever their arguments: an untyped literal in a query can be given to a
/// type of the other user's own. Run with the path pinned.
fn look_alikes_sql(schemas: &str) -> String {
    // A role whose objects can't be a way into the session's user.
    let stranger = |owner: &str| {
        format!(
            "EXISTS (SELECT 1 FROM pg_catalog.pg_roles r WHERE r.oid = {owner}
                     AND NOT r.rolsuper AND r.rolname <> current_user)"
        )
    };
    format!(
        "SELECT x.what FROM (
            SELECT n.nspname || '.' || p.proname || '(' || pg_catalog.oidvectortypes(p.proargtypes) || ')' AS what
              FROM pg_catalog.pg_proc p JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace
             WHERE n.nspname IN ({schemas}) AND p.pronargs > 0 AND {function_owner}
               AND (p.proname LIKE 'pg\\_%'
                    OR EXISTS (SELECT 1 FROM pg_catalog.pg_proc b
                               JOIN pg_catalog.pg_namespace bn ON bn.oid = b.pronamespace
                               WHERE bn.nspname = 'pg_catalog' AND b.proname = p.proname))
            UNION ALL
            SELECT n.nspname || '.' || o.oprname AS what
              FROM pg_catalog.pg_operator o JOIN pg_catalog.pg_namespace n ON n.oid = o.oprnamespace
              LEFT JOIN pg_catalog.pg_proc f ON f.oid = o.oprcode
             WHERE n.nspname IN ({schemas}) AND ({operator_owner} OR {code_owner})
               AND EXISTS (SELECT 1 FROM pg_catalog.pg_operator b
                           JOIN pg_catalog.pg_namespace bn ON bn.oid = b.oprnamespace
                           WHERE bn.nspname = 'pg_catalog' AND b.oprname = o.oprname)
         ) x ORDER BY 1 LIMIT {NAMED}",
        function_owner = stranger("p.proowner"),
        operator_owner = stranger("o.oprowner"),
        code_owner = stranger("f.proowner"),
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

    /// Starts a read of metadata: like [`Self::enter_read`], and when there's
    /// no risk yet, its queries go [`guarded`] against one that comes up
    /// while it goes on. Not before PostgreSQL 11, which takes no cursor
    /// outside a transaction, nor on openGauss.
    pub(crate) async fn enter_metadata(&mut self, risk: bool) -> Result<Entered> {
        let outermost = self.shield.depth.load(Ordering::SeqCst) == 0;
        if outermost {
            self.shield.own = None;
            if !risk
                && trusts_catalog(self.variant)
                && self.variant != Variant::OpenGauss
                && self.version >= 110_000
            {
                let now = self
                    .text(
                        "SELECT pg_catalog.current_setting('search_path'), pg_catalog.current_setting('cursor_tuple_fraction')",
                    )
                    .await?;
                let setting = |i| {
                    let value = now.first().and_then(|r| r.get(i)).unwrap_or_default();
                    lit(self.variant, value)
                };
                self.shield.own = Some(Own {
                    path: setting(0),
                    fraction: setting(1),
                });
            }
        }
        self.enter_read(risk).await
    }

    /// Whether queries are going [`guarded`] now.
    pub(crate) fn guards(&self) -> bool {
        self.shield.own.is_some() && self.shield.depth.load(Ordering::SeqCst) > 0
    }

    /// `sql` as it has to be sent, when it's a query of a guarded read.
    pub(crate) fn guard(&self, sql: &str) -> Option<String> {
        let own = self.shield.own.as_ref().filter(|_| self.guards())?;
        is_query(sql).then(|| guarded(self.variant, sql.trim_end().trim_end_matches(';'), own))
    }

    /// Ends a metadata read, putting the path back after the outermost one.
    pub(crate) async fn leave_read(&mut self, entered: Entered) {
        drop(entered);
        if self.shield.depth.load(Ordering::SeqCst) == 0 {
            self.shield.own = None;
            if let Err(e) = self.unshield().await {
                // In the user's failed transaction: its rollback restores
                // the path, and the next read or run tries again.
                tracing::debug!("{:?}: search_path not restored: {e}", self.variant);
            }
        }
    }

    /// Puts the session's path back, if it's still pinned. Before anything
    /// of the user's runs; never while work of DBine's own goes on, which
    /// may send its statements through the user's entry points (a write's
    /// staging, counts and transaction go through `execute` and `commit`):
    /// those keep the pinned path until the work ends.
    pub(crate) async fn unshield(&mut self) -> Result<()> {
        if self.shield.depth.load(Ordering::SeqCst) > 0 {
            return Ok(());
        }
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
