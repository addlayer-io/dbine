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
//! are written ([`guarded`]).
//!
//! What reads or writes the user's data (copies, compares, a notebook's
//! writes) can't go in a cursor: it would take the server's parallel plans
//! away, and a table's triggers may need the session's path. Its statements
//! name every function, operator and type with its schema instead ([`Sys`]),
//! so there's nothing on the path to stand in for. DBine's actions on jobs,
//! databases, sessions and the profiler run nothing of the user's: always
//! with the path pinned ([`PgSession::action_risk`]).

use crate::catalog::lit;
use crate::references::trusts_catalog;
use crate::session::PgSession;
use crate::{err, Variant};
use dbine_driver::params::{BoundPart, BoundStatement};
use dbine_driver::{ObjectRef, Result};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// How many look-alikes are named to the user.
const NAMED: usize = 5;

/// How a statement of DBine's own names PostgreSQL's functions, operators
/// and types: with their schema, whatever the session's path says. Plain
/// on the variants that don't keep PostgreSQL's catalog, which may not read
/// them that way.
#[derive(Clone, Copy)]
pub(crate) struct Sys(bool);

impl Sys {
    pub(crate) const PG: Sys = Sys(true);

    pub(crate) fn of(v: Variant) -> Sys {
        Sys(trusts_catalog(v))
    }

    /// The operator `o`. As `OPERATOR(…)` it binds tighter than a comparison
    /// and looser than arithmetic, whichever it is: always in parentheses.
    pub(crate) fn op(self, o: &str) -> String {
        if self.0 {
            format!("OPERATOR(pg_catalog.{o})")
        } else {
            o.to_string()
        }
    }

    /// The function, type or relation `name`.
    pub(crate) fn n(self, name: &str) -> String {
        if self.0 {
            format!("pg_catalog.{name}")
        } else {
            name.to_string()
        }
    }
}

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

/// A row lookup with its `ILIKE` as the operator it stands for, PostgreSQL's
/// own.
pub(crate) fn own_contains(v: Variant, mut statement: BoundStatement) -> BoundStatement {
    if trusts_catalog(v) {
        for part in &mut statement.parts {
            if let BoundPart::Text(t) = part {
                if let Some(before) = t.strip_suffix(" ILIKE ") {
                    *t = format!("{before} OPERATOR(pg_catalog.~~*) pg_catalog.like_escape(");
                } else if t == " ESCAPE '!'" {
                    *t = ", '!')".into();
                }
            }
        }
    }
    statement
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

    /// Whether the work with the user's data about to start needs the
    /// protected path: like [`Self::at_risk`], and also when the session's
    /// own path puts a schema before `pg_catalog`. There even a call whose
    /// arguments match a built-in's exactly goes to the look-alike, the
    /// client library's own type queries among them.
    pub(crate) async fn data_risk(&mut self) -> Result<bool> {
        if self.at_risk().await? {
            return Ok(true);
        }
        if !trusts_catalog(self.variant) || self.shield.depth.load(Ordering::SeqCst) > 0 {
            return Ok(false);
        }
        let first = self
            .text("SELECT (pg_catalog.current_schemas(true))[1]")
            .await?;
        let first = first.first().and_then(|r| r.get(0)).unwrap_or_default();
        // The session's own temporary schema never holds functions the path
        // finds, but it can go first.
        Ok(first != "pg_catalog" && !first.starts_with("pg_temp"))
    }

    /// The same for an action on the server that runs nothing of the user's
    /// (jobs, databases, sessions, the profiler): protected always. The
    /// search still runs, to name in the Monitor what it finds.
    pub(crate) async fn action_risk(&mut self) -> Result<bool> {
        let outermost = self.shield.depth.load(Ordering::SeqCst) == 0;
        Ok(self.at_risk().await? || (outermost && trusts_catalog(self.variant)))
    }

    /// `sql` (one query), its rows typed. In a guarded read it goes through a
    /// cursor like [`guarded`]'s, which outlives its message: a future
    /// dropped halfway leaves no transaction open.
    pub(crate) async fn typed(&self, sql: &str) -> Result<Vec<tokio_postgres::Row>> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let Some(own) = self.shield.own.as_ref().filter(|_| self.guards()) else {
            return self.client.query(sql, &[]).await.map_err(err);
        };
        let cursor = format!("dbine_typed_{}", N.fetch_add(1, Ordering::Relaxed));
        let open = format!(
            "SET LOCAL search_path TO {pin};
DECLARE {cursor} NO SCROLL CURSOR WITH HOLD FOR {sql}
;
SELECT pg_catalog.set_config('search_path', {path}, true)",
            pin = own_path(self.variant),
            path = own.path,
        );
        self.client.simple_query(&open).await.map_err(err)?;
        let rows = self
            .client
            .query(&format!("FETCH ALL FROM {cursor}"), &[])
            .await;
        if let Err(e) = self.client.simple_query(&format!("CLOSE {cursor}")).await {
            tracing::debug!("{:?}: cursor not closed: {e}", self.variant);
        }
        rows.map_err(err)
    }

    /// The operator that says two values of each of `table`'s `columns` are
    /// equal, with its schema: PostgreSQL's own, or, for a type of an
    /// extension (`citext`), the one its unique indexes use. That one comes
    /// from the type's default operator class, which only a superuser makes.
    pub(crate) async fn equals(&self, table: &str, columns: &[String]) -> Result<Vec<String>> {
        let own = Sys::of(self.variant).op("=");
        if !trusts_catalog(self.variant) || columns.is_empty() {
            return Ok(vec![own; columns.len()]);
        }
        let sql = format!(
            "SELECT a.attname::pg_catalog.text, pg_catalog.quote_ident(n.nspname::pg_catalog.text), o.oprname::pg_catalog.text
             FROM pg_catalog.pg_attribute a
             JOIN pg_catalog.pg_type t ON t.oid OPERATOR(pg_catalog.=) a.atttypid
             JOIN pg_catalog.pg_opclass c ON c.opcdefault
              AND c.opcintype OPERATOR(pg_catalog.=) CASE WHEN t.typtype::pg_catalog.text OPERATOR(pg_catalog.=) 'd' THEN t.typbasetype ELSE t.oid END
             JOIN pg_catalog.pg_am m ON m.oid OPERATOR(pg_catalog.=) c.opcmethod AND m.amname::pg_catalog.text OPERATOR(pg_catalog.=) 'btree'
             JOIN pg_catalog.pg_amop p ON p.amopfamily OPERATOR(pg_catalog.=) c.opcfamily AND p.amopstrategy::pg_catalog.int4 OPERATOR(pg_catalog.=) 3
              AND p.amoplefttype OPERATOR(pg_catalog.=) c.opcintype AND p.amoprighttype OPERATOR(pg_catalog.=) c.opcintype
             JOIN pg_catalog.pg_operator o ON o.oid OPERATOR(pg_catalog.=) p.amopopr
             JOIN pg_catalog.pg_namespace n ON n.oid OPERATOR(pg_catalog.=) o.oprnamespace
             WHERE a.attrelid OPERATOR(pg_catalog.=) {}::pg_catalog.regclass AND a.attnum::pg_catalog.int4 OPERATOR(pg_catalog.>) 0
               AND n.nspname::pg_catalog.text OPERATOR(pg_catalog.<>) 'pg_catalog'",
            lit(self.variant, table)
        );
        let found = self.text(&sql).await?;
        Ok(columns
            .iter()
            .map(|c| {
                found
                    .iter()
                    .find(|r| r.get(0) == Some(c.as_str()))
                    .and_then(|r| Some(format!("OPERATOR({}.{})", r.get(1)?, r.get(2)?)))
                    .unwrap_or_else(|| own.clone())
            })
            .collect())
    }

    /// Starts a metadata read: pinned if `risk` ([`Self::at_risk`]). Whatever
    /// names an object without its schema has to be resolved before.
    pub(crate) async fn enter_read(&mut self, risk: bool) -> Result<Entered> {
        if risk {
            self.pin().await?;
        }
        self.shield.depth.fetch_add(1, Ordering::SeqCst);
        Ok(Entered(self.shield.depth.clone()))
    }

    /// Pins the path, keeping the session's to put it back.
    async fn pin(&mut self) -> Result<()> {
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
        Ok(())
    }

    /// In the middle of an action, for a statement that runs the user's own
    /// code in this session, or that keeps the session's path for later: a
    /// job's procedure names its tables the way it does when the scheduler
    /// runs it, and openGauss stores the current schema with a new job. The
    /// statement itself must leave no name to the path. After it,
    /// [`Self::take_path`].
    pub(crate) async fn lend_path(&mut self) -> Result<bool> {
        let pinned = self.shield.saved.is_some();
        self.restore().await?;
        Ok(pinned)
    }

    /// Pins the path again after [`Self::lend_path`] (`lent`: its answer).
    pub(crate) async fn take_path(&mut self, lent: bool) -> Result<()> {
        if lent {
            self.pin().await?;
        }
        Ok(())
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
        self.restore().await
    }

    async fn restore(&mut self) -> Result<()> {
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

/// The functions, operators and types `sql` names without their schema: what
/// the session's path would decide. For the tests of the statements that
/// run with that path. An `=` in a `SET` list is an assignment.
#[cfg(test)]
pub(crate) fn loose_names(sql: &str) -> Vec<String> {
    /// Words that take a parenthesis without being a function on the path.
    const WORDS: &[&str] = &[
        "all",
        "and",
        "any",
        "array",
        "as",
        "by",
        "case",
        "coalesce",
        "copy",
        "else",
        "exists",
        "filter",
        "from",
        "in",
        "insert",
        "into",
        "merge_action",
        "not",
        "on",
        "operator",
        "or",
        "row",
        "select",
        "set",
        "then",
        "using",
        "values",
        "when",
        "where",
        "bit",
        "to",
        "stdout",
        "stdin",
    ];
    /// Types of the grammar: PostgreSQL's whatever the path.
    const TYPES: &[&str] = &["bit", "bigint", "timestamp"];
    let b: Vec<char> = sql.chars().collect();
    let (mut i, mut out) = (0, Vec::new());
    let mut set_list = false;
    let mut last = String::new(); // the last token
    let word = |c: char| c.is_alphanumeric() || c == '_';
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '-' && b.get(i + 1) == Some(&'-') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '\'' || c == '"' {
            i += 1;
            while i < b.len() && (b[i] != c || b.get(i + 1) == Some(&c)) {
                i += if b[i] == c { 2 } else { 1 };
            }
            i += 1;
        } else if word(c) {
            while i < b.len() && word(b[i]) {
                i += 1;
            }
            let w: String = b[start..i].iter().collect::<String>().to_lowercase();
            let next = b[i..].iter().find(|c| !c.is_whitespace());
            match w.as_str() {
                "operator" => {
                    while b[i] != ')' {
                        i += 1;
                    }
                    i += 1;
                    let named: String = b[start..i].iter().collect();
                    if !named.contains('.') {
                        out.push(named);
                    }
                }
                "cast" => {
                    // To a type of the grammar's.
                    let to: String = b[i..].iter().take_while(|c| **c != ')').collect();
                    if !to.to_lowercase().ends_with(" as timestamp with time zone") {
                        out.push("cast()".into());
                    }
                }
                "set" => set_list = true,
                "where" | "from" | "when" => set_list = false,
                _ if c.is_ascii_digit() || last == "." => {}
                _ if last == "::" && next != Some(&'.') && !TYPES.contains(&w.as_str()) => {
                    out.push(format!("::{w}"))
                }
                _ if next == Some(&'(')
                    && !last.eq_ignore_ascii_case("into")
                    && !WORDS.contains(&w.as_str()) =>
                {
                    out.push(format!("{w}()"))
                }
                "is" => {
                    let rest: String = b[i..].iter().take(20).collect();
                    let rest = rest.trim_start().to_lowercase();
                    if rest.starts_with("distinct") || rest.starts_with("not distinct") {
                        out.push("IS DISTINCT FROM".into());
                    }
                }
                "ilike" | "like" | "in" | "between" | "nullif" => out.push(w.to_uppercase()),
                _ => {}
            }
        } else if "+-*/<>=~!@#%^&|`?".contains(c) {
            while i < b.len() && "+-*/<>=~!@#%^&|`?".contains(b[i]) {
                i += 1;
            }
            let op: String = b[start..i].iter().collect();
            let before_digit = op == "-" && b.get(i).is_some_and(char::is_ascii_digit);
            let sign = before_digit
                && (last == "("
                    || last == "THEN"
                    || last == "OPERATOR"
                    || last == "["
                    || last == ",");
            let star = op == "*" && (last == "(" || last == "SELECT");
            // `=>` names an argument.
            if !(sign || star || op == "=>" || (op == "=" && set_list)) {
                out.push(op);
            }
        } else if c == ':' && b.get(i + 1) == Some(&':') {
            i += 2;
        } else {
            i += 1;
        }
        last = b[start..i].iter().collect();
        if last.starts_with("OPERATOR") {
            last = "OPERATOR".into();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::lookup;
    use dbine_driver::sql::Quote;
    use dbine_driver::{WriteMode, WriteSpec};

    #[test]
    fn loose_names_are_found() {
        for (sql, found) in [
            ("SELECT count(*) FROM t", vec!["count()"]),
            ("SELECT a = b, a || 'x'", vec!["=", "||"]),
            (
                "SELECT a::text, pg_catalog.md5(b::pg_catalog.text)",
                vec!["::text"],
            ),
            ("SELECT a IS DISTINCT FROM b", vec!["IS DISTINCT FROM"]),
            (
                "SELECT a FROM t WHERE a ILIKE 'x' AND b IN (1)",
                vec!["ILIKE", "IN"],
            ),
            ("SELECT a OPERATOR(=) b", vec!["OPERATOR(=)"]),
            (
                "UPDATE t SET a = s.a FROM s WHERE (s.k OPERATOR(pg_catalog.=) -1)",
                vec![],
            ),
            (
                "-- f(x) = 1\nCALL p.q(a => 1, b => CAST('x' AS TIMESTAMP WITH TIME ZONE), c => 1::bigint)",
                vec![],
            ),
            ("SELECT CAST(a AS text), '--', f(1)", vec!["cast()", "f()"]),
            (
                "SELECT pg_catalog.count(*), 'a = f(x)', \"f(x) = 1\" FROM t",
                vec![],
            ),
        ] {
            assert_eq!(loose_names(sql), found, "{sql}");
        }
    }

    #[test]
    fn the_writes_and_the_lookup_leave_nothing_to_the_path() {
        use dbine_driver::write::{staged_plan_with, Names, StageFlavor};
        let eq = Sys::PG.op("=");
        for mode in WriteMode::WITH_INSERT_NEW {
            let spec = WriteSpec {
                table: ObjectRef {
                    kind: "table".into(),
                    schema: Some("public".into()),
                    name: "t".into(),
                },
                columns: vec!["a".into(), "b".into(), "c".into()],
                key: vec!["a".into(), "b".into()],
                mode,
            };
            let names = Names {
                count: Sys::PG.n("count"),
                equals: vec![eq.clone(), "OPERATOR(ext.=)".into()],
            };
            let plan = staged_plan_with(StageFlavor::Postgres, &spec, "st", &names).unwrap();
            for st in &plan.apply {
                for sql in std::iter::once(&st.sql).chain(&st.count) {
                    assert_eq!(loose_names(sql), Vec::<String>::new(), "{sql}");
                }
            }
        }
        let style = lookup::LookupStyle {
            quote: Quote::Double,
            limit: dbine_driver::aggregate::RowLimit::Limit,
            contains: lookup::Contains::Ilike,
        };
        let built =
            lookup::lookup_statement(&style, "\"t\"", &["id".into()], Some("n"), "x", 5).unwrap();
        let sql = own_contains(Variant::Postgres, built.clone()).render(|_| "'x'".into());
        assert_eq!(loose_names(&sql), Vec::<String>::new(), "{sql}");
        // A variant without PostgreSQL's catalog keeps its own way.
        assert_eq!(own_contains(Variant::Redshift, built.clone()), built);
    }
}
