//! What a console statement is, and its parts.
//!
//! The console speaks LanceDB SQL, the DataFusion dialect LanceDB
//! Enterprise runs: queries and `INSERT` go to DataFusion over LanceDB's own
//! table provider (see `query`); `UPDATE`, `DELETE` and the DDL map to the
//! LanceDB calls that do them, which take SQL expressions and filters
//! themselves. The table operations LanceDB SQL leaves to the SDK (a plain
//! nullable column, dropping, renaming or retyping one, building an index
//! with its parameters) are statements of the same style here, so a
//! definition or a sync script is text that runs.

use lancedb::arrow::arrow_schema::DataType;

/// A column of a CREATE TABLE or an ADD COLUMN.
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnSpec {
    pub name: String,
    pub data_type: DataType,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AlterOp {
    /// A nullable (or NOT NULL, for an empty table) column of nulls.
    AddColumn(ColumnSpec),
    /// A column filled with a SQL expression over each row.
    AddColumnAs {
        name: String,
        expr: String,
    },
    DropColumn(String),
    RenameColumn {
        from: String,
        to: String,
    },
    SetType {
        column: String,
        data_type: DataType,
    },
    DropNotNull(String),
    SetNotNull(String),
    RenameTable(String),
    SetPrimaryKey(Vec<String>),
    /// The table's configuration (Lance's key-value config: auto cleanup…).
    Config(MapChange),
    /// The schema's metadata (Arrow's key-value metadata).
    Metadata(MapChange),
}

/// A change to a table's key-value map: `SET` adds or replaces keys, `UNSET`
/// removes them, `REPLACE` leaves exactly these.
#[derive(Debug, Clone, PartialEq)]
pub enum MapChange {
    Set(Vec<(String, String)>),
    Unset(Vec<String>),
    Replace(Vec<(String, String)>),
}

/// What `OPTIMIZE` does: LanceDB's optimize actions.
#[derive(Debug, Clone, PartialEq)]
pub enum Optimize {
    /// Compaction, pruning (versions older than 7 days) and index updates.
    All,
    /// Small files merged, deleted rows dropped from disk.
    Compact,
    /// Versions older than this many seconds removed, with their files
    /// (tagged ones stay).
    Prune { older_than_secs: u64 },
    /// The rows added since an index was built put in it (`retrain`: the
    /// index built again from all the rows); one index, or all of them.
    Index { name: Option<String>, retrain: bool },
}

/// LanceDB's default for pruning: versions older than 7 days.
pub const PRUNE_DAYS: u64 = 7;

/// Where a clone starts in the source's history.
#[derive(Debug, Clone, PartialEq)]
pub enum CloneAt {
    Version(u64),
    Tag(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    /// SELECT, WITH, VALUES, EXPLAIN, DESCRIBE, SHOW: DataFusion, read only.
    Query,
    /// INSERT INTO: DataFusion, writing through the table provider.
    Insert,
    Update {
        table: String,
        set: Vec<(String, String)>,
        filter: Option<String>,
    },
    Delete {
        table: String,
        filter: Option<String>,
    },
    CreateTable {
        name: String,
        if_not_exists: bool,
        columns: Vec<ColumnSpec>,
        primary_key: Vec<String>,
    },
    CreateTableAs {
        name: String,
        if_not_exists: bool,
        query: String,
    },
    CloneTable {
        name: String,
        source: String,
        at: Option<CloneAt>,
    },
    DropTable {
        name: String,
        if_exists: bool,
    },
    AlterTable {
        name: String,
        ops: Vec<AlterOp>,
    },
    CreateIndex {
        name: Option<String>,
        table: String,
        columns: Vec<String>,
        using: Option<String>,
        with: Vec<(String, String)>,
        if_not_exists: bool,
    },
    DropIndex {
        name: String,
        table: String,
    },
    /// `OPTIMIZE <table> [COMPACT | PRUNE [OLDER THAN <n> DAYS|HOURS|MINUTES]
    /// | INDEX [<index>] [RETRAIN]]`.
    Optimize {
        table: String,
        what: Optimize,
    },
    /// `CREATE TAG '<tag>' ON <table> [AT VERSION <n>]`.
    CreateTag {
        table: String,
        tag: String,
        version: Option<u64>,
    },
    /// `DROP TAG '<tag>' ON <table>`.
    DropTag {
        table: String,
        tag: String,
    },
    /// `RESTORE TABLE <table> TO VERSION <n> | TO TAG '<tag>'`: a new
    /// version with the table as it was then.
    Restore {
        table: String,
        to: CloneAt,
    },
}

impl Stmt {
    /// Changes data or structure (refused on a read-only connection).
    pub fn writes(&self) -> bool {
        !matches!(self, Stmt::Query)
    }
}

/// What the console runs, for the error on anything else.
pub const ACCEPTED: &str = "SELECT, WITH, VALUES, EXPLAIN, DESCRIBE, SHOW, INSERT, UPDATE, DELETE, \
CREATE TABLE, CREATE TABLE … AS, CREATE TABLE … CLONE, DROP TABLE, ALTER TABLE, CREATE INDEX, DROP INDEX, \
OPTIMIZE, CREATE TAG, DROP TAG y RESTORE TABLE";

pub fn parse(text: &str) -> Result<Stmt, String> {
    let mut c = Cur::new(text);
    c.ws();
    let body = c.s;
    if body.is_empty() {
        return Err("No hay ninguna sentencia para ejecutar.".into());
    }
    if body.starts_with('(') {
        return Ok(Stmt::Query);
    }
    let word = c.peek_word().to_ascii_uppercase();
    match word.as_str() {
        "SELECT" | "WITH" | "VALUES" | "EXPLAIN" | "DESCRIBE" | "DESC" | "SHOW" => Ok(Stmt::Query),
        "INSERT" => Ok(Stmt::Insert),
        "UPDATE" | "DELETE" => dml(body),
        "CREATE" => {
            c.word();
            if c.kw("TABLE") {
                create_table(&mut c)
            } else if c.kw("INDEX") {
                create_index(&mut c)
            } else if c.kw("TAG") {
                let tag = c.string()?;
                let table = on_table(
                    &mut c,
                    "CREATE TAG '<etiqueta>' ON <tabla> [AT VERSION <n>]",
                )?;
                let version = if c.kw("AT") {
                    c.kw("VERSION");
                    Some(c.number()?)
                } else {
                    None
                };
                c.end()?;
                Ok(Stmt::CreateTag {
                    table,
                    tag,
                    version,
                })
            } else if c.kws(&["UNIQUE", "INDEX"]) {
                Err("LanceDB no tiene índices únicos: sus índices escalares (BTREE, BITMAP, LABEL_LIST) no imponen unicidad.".into())
            } else {
                Err(refused(body))
            }
        }
        "DROP" => {
            c.word();
            if c.kw("TABLE") {
                let if_exists = c.kws(&["IF", "EXISTS"]);
                let name = c.name()?;
                c.end()?;
                Ok(Stmt::DropTable { name, if_exists })
            } else if c.kw("TAG") {
                let tag = c.string()?;
                let table = on_table(&mut c, "DROP TAG '<etiqueta>' ON <tabla>")?;
                c.end()?;
                Ok(Stmt::DropTag { table, tag })
            } else if c.kw("INDEX") {
                let name = c.name()?;
                if !c.kw("ON") {
                    return Err(
                        "DROP INDEX necesita la tabla: DROP INDEX <índice> ON <tabla>".into(),
                    );
                }
                let table = c.name()?;
                c.end()?;
                Ok(Stmt::DropIndex { name, table })
            } else {
                Err(refused(body))
            }
        }
        "ALTER" => {
            c.word();
            if !c.kw("TABLE") {
                return Err(refused(body));
            }
            let name = c.name()?;
            let mut ops = Vec::new();
            for part in crate::types::split_top(c.rest(), ',') {
                ops.push(alter_op(part)?);
            }
            Ok(Stmt::AlterTable { name, ops })
        }
        "OPTIMIZE" => {
            c.word();
            c.kw("TABLE");
            let table = c.name()?;
            let what = if c.kw("COMPACT") {
                Optimize::Compact
            } else if c.kw("PRUNE") {
                let mut secs = PRUNE_DAYS * 86_400;
                if c.kws(&["OLDER", "THAN"]) {
                    let n = c.number()?;
                    let unit = c.word().to_ascii_uppercase();
                    secs = n * match unit.trim_end_matches('S') {
                        "DAY" => 86_400,
                        "HOUR" => 3_600,
                        "MINUTE" => 60,
                        _ => return Err("PRUNE OLDER THAN <n> DAYS, HOURS o MINUTES".into()),
                    };
                }
                Optimize::Prune {
                    older_than_secs: secs,
                }
            } else if c.kw("INDEX") || c.kw("INDEXES") {
                // One index by name (quoted if it's called "retrain"), or all.
                let mut name = None;
                let mut retrain = c.kw("RETRAIN");
                if !retrain {
                    c.ws();
                    if !c.s.is_empty() {
                        name = Some(c.name()?);
                        retrain = c.kw("RETRAIN");
                    }
                }
                Optimize::Index { name, retrain }
            } else {
                Optimize::All
            };
            c.end()?;
            Ok(Stmt::Optimize { table, what })
        }
        "RESTORE" => {
            c.word();
            c.kw("TABLE");
            let table = c.name()?;
            if !c.kw("TO") {
                return Err("RESTORE TABLE <tabla> TO VERSION <n> | TO TAG '<etiqueta>'".into());
            }
            let to = if c.kw("TAG") {
                CloneAt::Tag(c.string()?)
            } else {
                c.kw("VERSION");
                CloneAt::Version(c.number()?)
            };
            c.end()?;
            Ok(Stmt::Restore { table, to })
        }
        _ => Err(refused(body)),
    }
}

/// `ON <table>`, or the statement's form as the error.
fn on_table(c: &mut Cur, form: &str) -> Result<String, String> {
    if c.kw("ON") {
        c.kw("TABLE");
        c.name()
    } else {
        Err(form.to_string())
    }
}

/// `('k' = 'v', …)` for SET and REPLACE, `('k', …)` for UNSET.
fn map_change(c: &mut Cur, verb: &str) -> Result<MapChange, String> {
    let body = c.parens()?;
    c.end()?;
    let mut pairs = Vec::new();
    let mut keys = Vec::new();
    for part in crate::types::split_top(body, ',') {
        if part.trim().is_empty() {
            continue;
        }
        let mut p = Cur::new(part);
        let key = p.string()?;
        if verb == "UNSET" {
            p.end()?;
            keys.push(key);
            continue;
        }
        p.ws();
        let Some(rest) = p.s.strip_prefix('=') else {
            return Err(format!("Falta «= 'valor'» después de '{key}'."));
        };
        p.s = rest;
        let value = p.string()?;
        p.end()?;
        pairs.push((key, value));
    }
    Ok(match verb {
        "SET" => MapChange::Set(pairs),
        "UNSET" => MapChange::Unset(keys),
        _ => MapChange::Replace(pairs),
    })
}

fn refused(body: &str) -> String {
    let first: String = body.chars().take(40).collect();
    format!("LanceDB no ejecuta «{first}…». La consola acepta {ACCEPTED}.")
}

/// UPDATE and DELETE through DataFusion's SQL parser: the set values and
/// the filter go to LanceDB as the SQL text they are.
fn dml(body: &str) -> Result<Stmt, String> {
    use lancedb::datafusion::sql::sqlparser::ast::{
        AssignmentTarget, FromTable, ObjectName, Statement, TableFactor,
    };
    use lancedb::datafusion::sql::sqlparser::dialect::GenericDialect;
    use lancedb::datafusion::sql::sqlparser::parser::Parser;

    let mut parsed = Parser::parse_sql(&GenericDialect {}, body).map_err(|e| e.to_string())?;
    if parsed.len() != 1 {
        return Err("Una sentencia por vez.".into());
    }
    let name_of = |n: &ObjectName| -> String {
        n.0.iter()
            .map(|p| {
                p.as_ident()
                    .map(|i| i.value.clone())
                    .unwrap_or_else(|| p.to_string())
            })
            .collect::<Vec<_>>()
            .join(".")
    };
    let table_of = |f: &TableFactor| -> Result<String, String> {
        match f {
            TableFactor::Table { name, .. } => Ok(name_of(name)),
            other => Err(format!("No es una tabla: {other}")),
        }
    };
    match parsed.remove(0) {
        Statement::Update(u) => {
            if !u.table.joins.is_empty() || u.from.is_some() {
                return Err("LanceDB actualiza una sola tabla, sin FROM ni JOIN.".into());
            }
            let table = table_of(&u.table.relation)?;
            let mut set = Vec::new();
            for a in u.assignments {
                let AssignmentTarget::ColumnName(col) = a.target else {
                    return Err("Asigná las columnas de a una: SET a = …, b = …".into());
                };
                set.push((name_of(&col), a.value.to_string()));
            }
            Ok(Stmt::Update {
                table,
                set,
                filter: u.selection.map(|e| e.to_string()),
            })
        }
        Statement::Delete(d) => {
            let from = match d.from {
                FromTable::WithFromKeyword(f) | FromTable::WithoutKeyword(f) => f,
            };
            if from.len() != 1 || !from[0].joins.is_empty() || d.using.is_some() {
                return Err("LanceDB borra de una sola tabla, sin USING ni JOIN.".into());
            }
            Ok(Stmt::Delete {
                table: table_of(&from[0].relation)?,
                filter: d.selection.map(|e| e.to_string()),
            })
        }
        _ => Err(refused(body)),
    }
}

fn create_table(c: &mut Cur) -> Result<Stmt, String> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let name = c.name()?;
    if c.kw("AS") {
        let query = c.rest().to_string();
        if query.is_empty() {
            return Err("Falta la consulta después de AS.".into());
        }
        return Ok(Stmt::CreateTableAs {
            name,
            if_not_exists,
            query,
        });
    }
    if c.kw("CLONE") {
        let source = c.name()?;
        let at = if c.kw("AT") {
            if c.kw("TAG") {
                Some(CloneAt::Tag(c.string()?))
            } else {
                c.kw("VERSION");
                Some(CloneAt::Version(c.number()?))
            }
        } else {
            None
        };
        c.end()?;
        return Ok(Stmt::CloneTable { name, source, at });
    }
    let body = c.parens()?;
    c.end()?;
    let mut columns = Vec::new();
    let mut primary_key = Vec::new();
    for part in crate::types::split_top(body, ',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let mut p = Cur::new(part);
        if p.kws(&["PRIMARY", "KEY"]) {
            primary_key = name_list(p.parens()?)?;
            continue;
        }
        let (col, inline_key) = column_spec(part)?;
        if inline_key {
            primary_key = vec![col.name.clone()];
        }
        columns.push(col);
    }
    for k in &primary_key {
        match columns.iter_mut().find(|c| &c.name == k) {
            // A key column can't hold nulls.
            Some(c) => c.nullable = false,
            None => {
                return Err(format!(
                    "La clave primaria nombra una columna que no existe: {k}"
                ))
            }
        }
    }
    if columns.is_empty() {
        return Err("Una tabla necesita al menos una columna.".into());
    }
    Ok(Stmt::CreateTable {
        name,
        if_not_exists,
        columns,
        primary_key,
    })
}

/// `name type [NOT NULL | NULL] [PRIMARY KEY]`, and whether it said
/// PRIMARY KEY.
fn column_spec(part: &str) -> Result<(ColumnSpec, bool), String> {
    let (name, rest) = crate::types::split_name(part)?;
    let mut ty = rest.trim();
    let mut nullable = true;
    let mut key = false;
    loop {
        if let Some(t) = strip_kw_suffix(ty, &["PRIMARY", "KEY"]) {
            key = true;
            nullable = false;
            ty = t;
        } else if let Some(t) = strip_kw_suffix(ty, &["NOT", "NULL"]) {
            nullable = false;
            ty = t;
        } else if let Some(t) = strip_kw_suffix(ty, &["NULL"]) {
            ty = t;
        } else {
            break;
        }
    }
    let data_type = crate::types::parse_type(ty).map_err(|e| format!("{name}: {e}"))?;
    Ok((
        ColumnSpec {
            name,
            data_type,
            nullable,
        },
        key,
    ))
}

/// `s` without the trailing words `kws` (any case, any spacing).
fn strip_kw_suffix<'a>(s: &'a str, kws: &[&str]) -> Option<&'a str> {
    let mut rest = s.trim_end();
    for kw in kws.iter().rev() {
        let n = rest.len().checked_sub(kw.len())?;
        if !rest.is_char_boundary(n) || !rest[n..].eq_ignore_ascii_case(kw) {
            return None;
        }
        let before = &rest[..n];
        if !before.ends_with(char::is_whitespace) {
            return None;
        }
        rest = before.trim_end();
    }
    Some(rest)
}

fn name_list(body: &str) -> Result<Vec<String>, String> {
    crate::types::split_top(body, ',')
        .into_iter()
        .map(|n| {
            let mut c = Cur::new(n);
            let name = c.name()?;
            c.end()?;
            Ok(name)
        })
        .collect()
}

fn alter_op(part: &str) -> Result<AlterOp, String> {
    let mut c = Cur::new(part);
    if c.kw("ADD") {
        c.kw("COLUMN");
        c.kws(&["IF", "NOT", "EXISTS"]);
        let rest = c.s;
        let (name, after) = crate::types::split_name(&format!("{rest} "))
            .map(|(n, a)| (n, a.trim().to_string()))?;
        let mut a = Cur::new(&after);
        if a.kw("AS") {
            return Ok(AlterOp::AddColumnAs {
                name,
                expr: a.rest().to_string(),
            });
        }
        let (spec, _) = column_spec(rest)?;
        return Ok(AlterOp::AddColumn(spec));
    }
    if c.kw("DROP") {
        c.kw("COLUMN");
        c.kws(&["IF", "EXISTS"]);
        let name = c.name()?;
        c.end()?;
        return Ok(AlterOp::DropColumn(name));
    }
    if c.kw("RENAME") {
        if c.kw("TO") {
            let to = c.name()?;
            c.end()?;
            return Ok(AlterOp::RenameTable(to));
        }
        c.kw("COLUMN");
        let from = c.name()?;
        if !c.kw("TO") {
            return Err("RENAME COLUMN <columna> TO <nombre nuevo>".into());
        }
        let to = c.name()?;
        c.end()?;
        return Ok(AlterOp::RenameColumn { from, to });
    }
    if c.kw("ALTER") {
        c.kw("COLUMN");
        let column = c.name()?;
        if c.kw("TYPE") || c.kws(&["SET", "DATA", "TYPE"]) {
            let data_type =
                crate::types::parse_type(c.rest()).map_err(|e| format!("{column}: {e}"))?;
            return Ok(AlterOp::SetType { column, data_type });
        }
        if c.kws(&["DROP", "NOT", "NULL"]) {
            c.end()?;
            return Ok(AlterOp::DropNotNull(column));
        }
        if c.kws(&["SET", "NOT", "NULL"]) {
            c.end()?;
            return Ok(AlterOp::SetNotNull(column));
        }
        return Err(format!(
            "ALTER COLUMN {column}: LanceDB cambia el tipo (TYPE …) o deja aceptar nulos (DROP NOT NULL)."
        ));
    }
    for verb in ["SET", "UNSET", "REPLACE"] {
        if c.kws(&[verb, "CONFIG"]) {
            return Ok(AlterOp::Config(map_change(&mut c, verb)?));
        }
        if c.kws(&[verb, "METADATA"]) {
            return Ok(AlterOp::Metadata(map_change(&mut c, verb)?));
        }
    }
    if c.kws(&["SET", "UNENFORCED", "PRIMARY", "KEY"]) {
        let cols = name_list(c.parens()?)?;
        c.end()?;
        return Ok(AlterOp::SetPrimaryKey(cols));
    }
    Err(format!(
        "LanceDB no hace «{}» en ALTER TABLE: ADD COLUMN, DROP COLUMN, RENAME COLUMN, RENAME TO, ALTER COLUMN … TYPE / DROP NOT NULL, SET UNENFORCED PRIMARY KEY y SET, UNSET o REPLACE CONFIG / METADATA.",
        part.trim()
    ))
}

fn create_index(c: &mut Cur) -> Result<Stmt, String> {
    let if_not_exists = c.kws(&["IF", "NOT", "EXISTS"]);
    let name = if c.peek_word().eq_ignore_ascii_case("ON") {
        None
    } else {
        Some(c.name()?)
    };
    if !c.kw("ON") {
        return Err(
            "CREATE INDEX [nombre] ON <tabla> (<columna>) [USING <tipo>] [WITH (…)]".into(),
        );
    }
    let table = c.name()?;
    let mut using = None;
    if c.kw("USING") {
        using = Some(c.word_any()?);
    }
    let columns = name_list(c.parens()?)?;
    if c.kw("USING") {
        using = Some(c.word_any()?);
    }
    let mut with = Vec::new();
    if c.kw("WITH") {
        for kv in crate::types::split_top(c.parens()?, ',') {
            if kv.trim().is_empty() {
                continue;
            }
            let (k, v) = kv
                .split_once('=')
                .ok_or_else(|| format!("Parámetro sin valor: {}", kv.trim()))?;
            let v = v.trim();
            let v = v
                .strip_prefix('\'')
                .and_then(|v| v.strip_suffix('\''))
                .map(|v| v.replace("''", "'"))
                .unwrap_or_else(|| v.to_string());
            with.push((k.trim().to_ascii_lowercase(), v));
        }
    }
    c.end()?;
    Ok(Stmt::CreateIndex {
        name,
        table,
        columns,
        using,
        with,
        if_not_exists,
    })
}

/// A cursor over a statement's text.
struct Cur<'a> {
    s: &'a str,
}

impl<'a> Cur<'a> {
    fn new(s: &'a str) -> Self {
        let s = s.trim();
        let s = s.trim_end_matches(';').trim_end();
        Cur { s }
    }

    /// Skips blanks and comments.
    fn ws(&mut self) {
        loop {
            let t = self.s.trim_start();
            if let Some(rest) = t.strip_prefix("--") {
                self.s = rest.split_once('\n').map(|(_, r)| r).unwrap_or("");
            } else if let Some(rest) = t.strip_prefix("/*") {
                self.s = rest.split_once("*/").map(|(_, r)| r).unwrap_or("");
            } else {
                self.s = t;
                return;
            }
        }
    }

    fn peek_word(&mut self) -> &'a str {
        self.ws();
        let end = self
            .s
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(self.s.len());
        &self.s[..end]
    }

    fn word(&mut self) -> &'a str {
        let w = self.peek_word();
        self.s = &self.s[w.len()..];
        w
    }

    fn word_any(&mut self) -> Result<String, String> {
        let w = self.word();
        if w.is_empty() {
            Err(format!("Se esperaba una palabra en «{}»", self.s))
        } else {
            Ok(w.to_string())
        }
    }

    fn kw(&mut self, k: &str) -> bool {
        if self.peek_word().eq_ignore_ascii_case(k) {
            self.word();
            true
        } else {
            false
        }
    }

    /// A sequence of keywords, all or none.
    fn kws(&mut self, ks: &[&str]) -> bool {
        let save = self.s;
        for k in ks {
            if !self.kw(k) {
                self.s = save;
                return false;
            }
        }
        true
    }

    /// A name, bare or in double quotes (or backticks).
    fn name(&mut self) -> Result<String, String> {
        self.ws();
        for q in ['"', '`'] {
            if let Some(rest) = self.s.strip_prefix(q) {
                let mut out = String::new();
                let mut it = rest.char_indices().peekable();
                while let Some((i, ch)) = it.next() {
                    if ch == q {
                        if matches!(it.peek(), Some((_, n)) if *n == q) {
                            out.push(q);
                            it.next();
                            continue;
                        }
                        self.s = &rest[i + 1..];
                        return Ok(out);
                    }
                    out.push(ch);
                }
                return Err(format!("Falta cerrar la comilla en {}", self.s));
            }
        }
        let end = self
            .s
            .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '$'))
            .unwrap_or(self.s.len());
        if end == 0 {
            return Err(format!("Se esperaba un nombre en «{}»", self.s));
        }
        let n = &self.s[..end];
        self.s = &self.s[end..];
        Ok(n.to_string())
    }

    fn string(&mut self) -> Result<String, String> {
        self.ws();
        let rest = self
            .s
            .strip_prefix('\'')
            .ok_or_else(|| format!("Se esperaba un texto entre comillas en «{}»", self.s))?;
        let mut out = String::new();
        let mut it = rest.char_indices().peekable();
        while let Some((i, ch)) = it.next() {
            if ch == '\'' {
                if matches!(it.peek(), Some((_, '\''))) {
                    out.push('\'');
                    it.next();
                    continue;
                }
                self.s = &rest[i + 1..];
                return Ok(out);
            }
            out.push(ch);
        }
        Err("Falta cerrar la comilla.".into())
    }

    fn number(&mut self) -> Result<u64, String> {
        let w = self.word();
        w.parse()
            .map_err(|_| format!("Se esperaba un número en lugar de «{w}»"))
    }

    /// The text inside the parentheses that start here.
    fn parens(&mut self) -> Result<&'a str, String> {
        self.ws();
        if !self.s.starts_with('(') {
            return Err(format!("Se esperaba «(» en «{}»", self.s));
        }
        let mut depth = 0i32;
        let mut quote: Option<char> = None;
        for (i, ch) in self.s.char_indices() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None => match ch {
                    '\'' | '"' | '`' => quote = Some(ch),
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            let inner = &self.s[1..i];
                            self.s = &self.s[i + 1..];
                            return Ok(inner);
                        }
                    }
                    _ => {}
                },
            }
        }
        Err("Falta cerrar un paréntesis.".into())
    }

    fn rest(&mut self) -> &'a str {
        self.ws();
        let r = self.s;
        self.s = "";
        r
    }

    fn end(&mut self) -> Result<(), String> {
        self.ws();
        if self.s.is_empty() {
            Ok(())
        } else {
            Err(format!("Sobra «{}» al final de la sentencia.", self.s))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lancedb::arrow::arrow_schema::Field;
    use std::sync::Arc;

    fn vec3() -> DataType {
        DataType::FixedSizeList(Arc::new(Field::new("item", DataType::Float32, true)), 3)
    }

    #[test]
    fn maintenance_statements() {
        let t = |s: &str| parse(s).unwrap_or_else(|e| panic!("{s}: {e}"));
        assert_eq!(
            t("OPTIMIZE docs"),
            Stmt::Optimize {
                table: "docs".into(),
                what: Optimize::All
            }
        );
        assert_eq!(
            t(r#"optimize table "My T" compact;"#),
            Stmt::Optimize {
                table: "My T".into(),
                what: Optimize::Compact
            }
        );
        assert_eq!(
            t("OPTIMIZE docs PRUNE"),
            Stmt::Optimize {
                table: "docs".into(),
                what: Optimize::Prune {
                    older_than_secs: 7 * 86_400
                }
            }
        );
        assert_eq!(
            t("OPTIMIZE docs PRUNE OLDER THAN 2 HOURS"),
            Stmt::Optimize {
                table: "docs".into(),
                what: Optimize::Prune {
                    older_than_secs: 7_200
                }
            }
        );
        assert_eq!(
            t("OPTIMIZE docs INDEX"),
            Stmt::Optimize {
                table: "docs".into(),
                what: Optimize::Index {
                    name: None,
                    retrain: false
                }
            }
        );
        assert_eq!(
            t("OPTIMIZE docs INDEX vec_idx RETRAIN"),
            Stmt::Optimize {
                table: "docs".into(),
                what: Optimize::Index {
                    name: Some("vec_idx".into()),
                    retrain: true
                }
            }
        );
        assert_eq!(
            t("OPTIMIZE docs INDEX RETRAIN"),
            Stmt::Optimize {
                table: "docs".into(),
                what: Optimize::Index {
                    name: None,
                    retrain: true
                }
            }
        );
        assert!(parse("OPTIMIZE docs PRUNE OLDER THAN 2 WEEKS").is_err());
        assert!(parse("OPTIMIZE docs VACUUM").is_err());
        assert_eq!(
            t("CREATE TAG 'release-1' ON docs AT VERSION 3"),
            Stmt::CreateTag {
                table: "docs".into(),
                tag: "release-1".into(),
                version: Some(3)
            }
        );
        assert_eq!(
            t("create tag 'it''s' on \"d\""),
            Stmt::CreateTag {
                table: "d".into(),
                tag: "it's".into(),
                version: None
            }
        );
        assert_eq!(
            t("DROP TAG 'v1' ON docs"),
            Stmt::DropTag {
                table: "docs".into(),
                tag: "v1".into()
            }
        );
        assert_eq!(
            t("RESTORE TABLE docs TO VERSION 4"),
            Stmt::Restore {
                table: "docs".into(),
                to: CloneAt::Version(4)
            }
        );
        assert_eq!(
            t("RESTORE docs TO TAG 'v1'"),
            Stmt::Restore {
                table: "docs".into(),
                to: CloneAt::Tag("v1".into())
            }
        );
        assert!(parse("RESTORE TABLE docs").is_err());
        assert!(parse("CREATE TAG v1 ON docs").is_err());
        for s in [
            "OPTIMIZE docs",
            "CREATE TAG 'a' ON t",
            "DROP TAG 'a' ON t",
            "RESTORE TABLE t TO VERSION 1",
        ] {
            assert!(t(s).writes(), "{s}");
        }
    }

    #[test]
    fn config_and_metadata_changes() {
        let ops = |s: &str| match parse(s).unwrap_or_else(|e| panic!("{s}: {e}")) {
            Stmt::AlterTable { ops, .. } => ops,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            ops("ALTER TABLE docs SET CONFIG ('lance.auto_cleanup.interval' = '20', 'a''b' = 'x, y')"),
            [AlterOp::Config(MapChange::Set(vec![
                ("lance.auto_cleanup.interval".into(), "20".into()),
                ("a'b".into(), "x, y".into())
            ]))]
        );
        assert_eq!(
            ops("ALTER TABLE docs UNSET CONFIG ('a', 'b')"),
            [AlterOp::Config(MapChange::Unset(vec![
                "a".into(),
                "b".into()
            ]))]
        );
        assert_eq!(
            ops("ALTER TABLE docs REPLACE METADATA ('owner' = 'ana'), SET METADATA ('x' = '1')"),
            [
                AlterOp::Metadata(MapChange::Replace(vec![("owner".into(), "ana".into())])),
                AlterOp::Metadata(MapChange::Set(vec![("x".into(), "1".into())]))
            ]
        );
        assert_eq!(
            ops("ALTER TABLE docs REPLACE CONFIG ()"),
            [AlterOp::Config(MapChange::Replace(vec![]))]
        );
        assert!(parse("ALTER TABLE docs SET CONFIG ('a')").is_err());
        assert!(parse("ALTER TABLE docs SET CONFIG (a = 'b')").is_err());
    }

    #[test]
    fn reads_go_to_datafusion() {
        for q in [
            "SELECT * FROM t",
            "  -- a comment\n select 1",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "VALUES (1)",
            "EXPLAIN SELECT * FROM t",
            "DESCRIBE t",
            "SHOW TABLES",
            "(SELECT 1)",
        ] {
            assert_eq!(parse(q), Ok(Stmt::Query), "{q}");
            assert!(!Stmt::Query.writes());
        }
        assert_eq!(parse("insert into t values (1)"), Ok(Stmt::Insert));
    }

    #[test]
    fn update_and_delete_keep_their_sql_expressions() {
        assert_eq!(
            parse(r#"UPDATE "My T" SET a = a + 1, "v" = [1.0, 2.0, 3.0] WHERE id = 'x''y'"#),
            Ok(Stmt::Update {
                table: "My T".into(),
                set: vec![
                    ("a".into(), "a + 1".into()),
                    ("v".into(), "[1.0, 2.0, 3.0]".into()),
                ],
                filter: Some("id = 'x''y'".into()),
            })
        );
        assert_eq!(
            parse("DELETE FROM t WHERE n > 2;"),
            Ok(Stmt::Delete {
                table: "t".into(),
                filter: Some("n > 2".into()),
            })
        );
        assert_eq!(
            parse("delete from t"),
            Ok(Stmt::Delete {
                table: "t".into(),
                filter: None,
            })
        );
    }

    #[test]
    fn create_table_takes_lance_types_and_a_key() {
        assert_eq!(
            parse(
                "CREATE TABLE IF NOT EXISTS docs (\n  id BIGINT NOT NULL,\n  \"Title\" VARCHAR,\n  vec FLOAT[3],\n  meta STRUCT(a INT, b VARCHAR),\n  PRIMARY KEY (id)\n)"
            ),
            Ok(Stmt::CreateTable {
                name: "docs".into(),
                if_not_exists: true,
                columns: vec![
                    ColumnSpec {
                        name: "id".into(),
                        data_type: DataType::Int64,
                        nullable: false,
                    },
                    ColumnSpec {
                        name: "Title".into(),
                        data_type: DataType::Utf8,
                        nullable: true,
                    },
                    ColumnSpec {
                        name: "vec".into(),
                        data_type: vec3(),
                        nullable: true,
                    },
                    ColumnSpec {
                        name: "meta".into(),
                        data_type: crate::types::parse_type("STRUCT(a INT, b VARCHAR)").unwrap(),
                        nullable: true,
                    },
                ],
                primary_key: vec!["id".into()],
            })
        );
        // An inline key is NOT NULL, as Lance needs.
        assert_eq!(
            parse("create table t (id int primary key)"),
            Ok(Stmt::CreateTable {
                name: "t".into(),
                if_not_exists: false,
                columns: vec![ColumnSpec {
                    name: "id".into(),
                    data_type: DataType::Int32,
                    nullable: false,
                }],
                primary_key: vec!["id".into()],
            })
        );
        assert!(parse("CREATE TABLE t (id NOSUCHTYPE)").is_err());
    }

    #[test]
    fn create_as_and_clone() {
        assert_eq!(
            parse("CREATE TABLE recent AS SELECT * FROM docs WHERE n > 1"),
            Ok(Stmt::CreateTableAs {
                name: "recent".into(),
                if_not_exists: false,
                query: "SELECT * FROM docs WHERE n > 1".into(),
            })
        );
        assert_eq!(
            parse("CREATE TABLE snap CLONE docs AT 42"),
            Ok(Stmt::CloneTable {
                name: "snap".into(),
                source: "docs".into(),
                at: Some(CloneAt::Version(42)),
            })
        );
        assert_eq!(
            parse("CREATE TABLE snap CLONE docs AT VERSION 7"),
            Ok(Stmt::CloneTable {
                name: "snap".into(),
                source: "docs".into(),
                at: Some(CloneAt::Version(7)),
            })
        );
        assert_eq!(
            parse("CREATE TABLE snap CLONE \"Docs\" AT TAG 'release-1'"),
            Ok(Stmt::CloneTable {
                name: "snap".into(),
                source: "Docs".into(),
                at: Some(CloneAt::Tag("release-1".into())),
            })
        );
        assert_eq!(
            parse("CREATE TABLE snap CLONE docs"),
            Ok(Stmt::CloneTable {
                name: "snap".into(),
                source: "docs".into(),
                at: None,
            })
        );
    }

    #[test]
    fn drops() {
        assert_eq!(
            parse("DROP TABLE IF EXISTS \"a b\""),
            Ok(Stmt::DropTable {
                name: "a b".into(),
                if_exists: true,
            })
        );
        assert_eq!(
            parse("drop index vec_idx on docs"),
            Ok(Stmt::DropIndex {
                name: "vec_idx".into(),
                table: "docs".into(),
            })
        );
    }

    #[test]
    fn alter_table_does_what_lance_can() {
        assert_eq!(
            parse(
                "ALTER TABLE docs ADD COLUMN n INT, ADD COLUMN s STRUCT(a INT, b INT), DROP COLUMN old, RENAME COLUMN a TO \"B\""
            ),
            Ok(Stmt::AlterTable {
                name: "docs".into(),
                ops: vec![
                    AlterOp::AddColumn(ColumnSpec {
                        name: "n".into(),
                        data_type: DataType::Int32,
                        nullable: true,
                    }),
                    AlterOp::AddColumn(ColumnSpec {
                        name: "s".into(),
                        data_type: crate::types::parse_type("STRUCT(a INT, b INT)").unwrap(),
                        nullable: true,
                    }),
                    AlterOp::DropColumn("old".into()),
                    AlterOp::RenameColumn {
                        from: "a".into(),
                        to: "B".into(),
                    },
                ],
            })
        );
        assert_eq!(
            parse("ALTER TABLE t ADD COLUMN doubled AS value * 2"),
            Ok(Stmt::AlterTable {
                name: "t".into(),
                ops: vec![AlterOp::AddColumnAs {
                    name: "doubled".into(),
                    expr: "value * 2".into(),
                }],
            })
        );
        assert_eq!(
            parse(
                "ALTER TABLE t ALTER COLUMN n TYPE BIGINT, ALTER COLUMN m SET DATA TYPE DOUBLE, ALTER COLUMN k DROP NOT NULL, ALTER COLUMN j SET NOT NULL"
            ),
            Ok(Stmt::AlterTable {
                name: "t".into(),
                ops: vec![
                    AlterOp::SetType {
                        column: "n".into(),
                        data_type: DataType::Int64,
                    },
                    AlterOp::SetType {
                        column: "m".into(),
                        data_type: DataType::Float64,
                    },
                    AlterOp::DropNotNull("k".into()),
                    AlterOp::SetNotNull("j".into()),
                ],
            })
        );
        assert_eq!(
            parse("ALTER TABLE t RENAME TO u"),
            Ok(Stmt::AlterTable {
                name: "t".into(),
                ops: vec![AlterOp::RenameTable("u".into())],
            })
        );
        assert_eq!(
            parse("ALTER TABLE t SET UNENFORCED PRIMARY KEY (id, k)"),
            Ok(Stmt::AlterTable {
                name: "t".into(),
                ops: vec![AlterOp::SetPrimaryKey(vec!["id".into(), "k".into()])],
            })
        );
        assert!(parse("ALTER TABLE t FROB n").is_err());
    }

    #[test]
    fn create_index_with_its_type_and_parameters() {
        assert_eq!(
            parse(
                "CREATE INDEX IF NOT EXISTS vec_idx ON docs (vec) USING IVF_HNSW_SQ WITH (metric = 'cosine', m = 16, ef_construction = 150)"
            ),
            Ok(Stmt::CreateIndex {
                name: Some("vec_idx".into()),
                table: "docs".into(),
                columns: vec!["vec".into()],
                using: Some("IVF_HNSW_SQ".into()),
                with: vec![
                    ("metric".into(), "cosine".into()),
                    ("m".into(), "16".into()),
                    ("ef_construction".into(), "150".into()),
                ],
                if_not_exists: true,
            })
        );
        // PostgreSQL's order: USING before the columns; no name.
        assert_eq!(
            parse("create index on docs using btree (id)"),
            Ok(Stmt::CreateIndex {
                name: None,
                table: "docs".into(),
                columns: vec!["id".into()],
                using: Some("btree".into()),
                with: vec![],
                if_not_exists: false,
            })
        );
    }

    #[test]
    fn anything_else_is_refused_with_what_runs() {
        let e = parse("COPY t TO '/tmp/x.csv'").unwrap_err();
        assert!(e.contains("SELECT"), "{e}");
        assert!(parse("CREATE EXTERNAL TABLE x STORED AS CSV LOCATION '/etc'").is_err());
        assert!(parse("SET datafusion.execution.batch_size = 1").is_err());
        assert!(parse("").is_err());
    }
}
