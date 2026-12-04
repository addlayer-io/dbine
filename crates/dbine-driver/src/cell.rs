//! The value viewer's read of one cell (`Session::cell_value`): the grid
//! gets values cut for display (binary at 1 KiB, long text at a driver's
//! cap), so the viewer asks again for that one value, by its row's key,
//! whole up to a byte limit.
//!
//! The limit (the viewer's setting, at most 128 MiB) keeps the answer under
//! the plugin protocol's frame however large the value is: the driver
//! converts the cell with every display cap lifted except binary, cut at the
//! limit ([`crate::values_up_to`]), and [`cap_value`] cuts what's left (a
//! text, or binary from a driver that doesn't go through
//! [`crate::json_bytes`]) at the same limit.
//!
//! SQL and CQL engines share [`sql_cell_value`]: `SELECT <column> FROM
//! <table> WHERE <key>` with the names quoted for the dialect and the key's
//! values bound ([`crate::Session::execute_bound`]), or, where the driver
//! doesn't bind, written by the driver's own update-script literals. A key
//! that matches more than one row is an error, never another row's value.

use crate::params::{BoundPart, BoundStatement, ParamValue};
use crate::sql::{qualified_name, quote_ident, Quote};
use crate::{Error, ObjectRef, QueryOutcome, Result, ResultColumn, Session};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One cell to read: the row's table and key, the column, the limit.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellRequest {
    #[serde(default)]
    pub table: ObjectRef,
    /// The row's key (primary key, `_id`, or a unique key) with its values
    /// as the grid has them.
    #[serde(default)]
    pub key: Vec<(String, Value)>,
    #[serde(default)]
    pub column: String,
    /// The result's columns (name, type, vector) for typed key literals, as
    /// `update_script_typed` takes them; may be empty.
    #[serde(default)]
    pub types: Vec<ResultColumn>,
    /// At most this many bytes of the value: a binary's bytes, a text's
    /// UTF-8 bytes. Held to 1 byte – [`MAX_CELL_BYTES`] by the reads here
    /// ([`clamp_limit`]), whatever the client asked.
    #[serde(default)]
    pub max_bytes: u64,
}

/// What [`crate::Session::cell_value`] read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CellValue {
    /// As the grid gives it (binary as `0x…`), whole up to `max_bytes`.
    #[serde(default)]
    pub value: Value,
    /// A row has that key (false: none does any more; value is null).
    #[serde(default)]
    pub found: bool,
    /// Cut at `max_bytes` (a binary's hex also ends in `…`).
    #[serde(default)]
    pub truncated: bool,
}

/// The engine's literal for a key value of `column`, as its update script
/// writes it.
pub type KeyLiteral<'a> = &'a (dyn Fn(&str, &Value) -> Result<String> + Send + Sync);

/// The table as a statement names it: its schema (when it has one) and its
/// name, each quoted for the dialect.
pub fn table_sql(quote: Quote, table: &ObjectRef) -> String {
    qualified_name(quote, table.schema(), &table.name)
}

/// `SELECT <col> FROM <table_sql> WHERE <k> = ? AND <n> IS NULL…`: one
/// parameter per non-null key value, in key order; and the (column, value)
/// pairs of those parameters, for a driver that writes them as literals.
pub fn cell_statement(
    quote: Quote,
    table_sql: &str,
    req: &CellRequest,
) -> Result<(BoundStatement, Vec<(String, Value)>)> {
    cell_statement_with(&|n| quote_ident(quote, n), table_sql, req)
}

/// [`cell_statement`] with the dialect's own quoting of a name (`ident`),
/// for a dialect whose rules [`Quote`] doesn't have: GoogleSQL escapes a
/// backtick and a backslash in a name with a backslash.
pub fn cell_statement_with(
    ident: &dyn Fn(&str) -> String,
    table_sql: &str,
    req: &CellRequest,
) -> Result<(BoundStatement, Vec<(String, Value)>)> {
    if req.key.is_empty() {
        return Err(Error::Unsupported(
            "falta la clave de la fila: sin ella no se lee una celda".into(),
        ));
    }
    let mut parts = Vec::new();
    let mut values = Vec::new();
    let mut pairs = Vec::new();
    let mut text = format!("SELECT {} FROM {table_sql} WHERE ", ident(&req.column));
    for (i, (col, v)) in req.key.iter().enumerate() {
        if i > 0 {
            text.push_str(" AND ");
        }
        text.push_str(&ident(col));
        let param = match v {
            Value::Null => {
                text.push_str(" IS NULL");
                continue;
            }
            Value::Array(_) | Value::Object(_) => {
                return Err(Error::Unsupported(format!(
                    "la clave tiene un valor compuesto en {col}: no se lee una celda por él"
                )))
            }
            Value::Number(n) => ParamValue::Number(n.to_string()),
            Value::String(s) => ParamValue::Text(s.clone()),
            Value::Bool(b) => ParamValue::Bool(*b),
        };
        text.push_str(" = ");
        parts.push(BoundPart::Text(std::mem::take(&mut text)));
        parts.push(BoundPart::Param(values.len()));
        values.push(param);
        pairs.push((col.clone(), v.clone()));
    }
    if !text.is_empty() {
        parts.push(BoundPart::Text(text));
    }
    Ok((BoundStatement { parts, values }, pairs))
}

/// `v` cut at `max` bytes ([`clamp_limit`]). Binary as the grid gives it (`0x` and hex
/// digits, maybe already cut: `…`) keeps at most `2·max` digits and ends in
/// `…` when cut (or when it already was); any other text is cut at most
/// `max` UTF-8 bytes on a character boundary, unmarked. Other values are
/// never cut. The flag: the value isn't whole.
pub fn cap_value(v: Value, max: u64) -> (Value, bool) {
    let max = limit(max);
    let Value::String(s) = v else {
        return (v, false);
    };
    if let Some(hex) = s.strip_prefix("0x") {
        let (digits, cut) = match hex.strip_suffix('…') {
            Some(d) => (d, true),
            None => (hex, false),
        };
        if digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            let keep = max.saturating_mul(2);
            if digits.len() > keep {
                return (Value::String(format!("0x{}…", &digits[..keep])), true);
            }
            return (Value::String(s), cut);
        }
    }
    if s.len() <= max {
        return (Value::String(s), false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (Value::String(s[..end].to_string()), true)
}

/// The cell `column` of the one row `out` holds, cut at `max` bytes: none
/// is `found: false`; more than one is an error (the key doesn't identify
/// a row, and another row's value must never be shown). Nothing back at
/// all (no columns and no cell: engines that name columns from what they
/// found, such as a document store, answer a missing row that way) is
/// `found: false` too.
pub fn take_cell(out: QueryOutcome, column: &str, max: u64) -> Result<CellValue> {
    if let Some(e) = out.error {
        return Err(Error::Query(e));
    }
    if out
        .results
        .iter()
        .all(|r| r.columns.is_empty() && r.rows.iter().all(|row| row.is_empty()))
    {
        return Ok(CellValue::default());
    }
    let Some(res) = out.results.into_iter().find(|r| !r.columns.is_empty()) else {
        return Err(Error::Query(format!(
            "la lectura no trajo la columna {column}"
        )));
    };
    if res.rows.len() > 1 || res.truncated {
        return Err(Error::Query(
            "la clave no identifica una sola fila: hay más de una con esos valores".into(),
        ));
    }
    let Some(row) = res.rows.into_iter().next() else {
        return Ok(CellValue::default());
    };
    let lower = column.to_lowercase();
    let at = res
        .columns
        .iter()
        .position(|c| c.name == column)
        .or_else(|| {
            res.columns
                .iter()
                .position(|c| c.name.to_lowercase() == lower)
        })
        .or((res.columns.len() == 1).then_some(0))
        .ok_or_else(|| Error::Query(format!("la lectura no trajo la columna {column}")))?;
    let value = row.into_iter().nth(at).unwrap_or(Value::Null);
    let (value, truncated) = cap_value(value, max);
    Ok(CellValue {
        value,
        found: true,
        truncated,
    })
}

/// The largest limit a read takes, whoever asks: as hex (2×) plus the
/// envelope, an answer stays under the plugin protocol's 512 MiB frame.
pub const MAX_CELL_BYTES: u64 = 128 << 20;

/// `max` held to 1 byte – [`MAX_CELL_BYTES`]: the request's limit comes
/// from the client (through Bastion, a remote one), never trusted as is.
pub fn clamp_limit(max: u64) -> u64 {
    max.clamp(1, MAX_CELL_BYTES)
}

/// `script` (a change script) when each of its lines fits an engine's
/// limit on a statement (`max` bytes; `limit` says it, `engine` names the
/// engine), else an error that says so, before anything is sent. A value
/// loaded from a file goes whole into one line, as hex (twice its size),
/// so a load past the limit is refused here; lines never make a statement
/// longer, so a script of many small statements passes.
pub fn fits_statement_limit(
    script: String,
    max: usize,
    engine: &str,
    limit: &str,
) -> Result<String> {
    match script.lines().map(str::len).max() {
        Some(n) if n > max => Err(Error::Unsupported(format!(
            "{engine} acepta sentencias de hasta {limit} y esta ocupa {:.1} MiB: el valor es demasiado grande para escribirlo así (un archivo se escribe en hex, el doble de su tamaño)",
            n as f64 / 1_048_576.0
        ))),
        _ => Ok(script),
    }
}

/// The clamped limit as the value scope's binary cut.
fn limit(max: u64) -> usize {
    usize::try_from(clamp_limit(max)).unwrap_or(usize::MAX)
}

/// Run `text` (a read of one row) with cells converted whole up to `max`
/// bytes, and take `column` of its row ([`take_cell`]).
pub async fn read_cell<S: Session + ?Sized>(
    s: &mut S,
    text: &str,
    column: &str,
    max: u64,
) -> Result<CellValue> {
    let mut out = QueryOutcome::default();
    crate::values_up_to(limit(max), s.execute(text, 2, &mut out)).await?;
    take_cell(out, column, max)
}

/// The cell `req` asks for on a SQL or CQL engine: [`cell_statement`] with
/// the key's values bound; a driver that can't bind (`Unsupported`, which
/// runs nothing) gets them as its literals (`lit`).
pub async fn sql_cell_value<S: Session + ?Sized>(
    s: &mut S,
    req: &CellRequest,
    quote: Quote,
    table_sql: &str,
    lit: KeyLiteral<'_>,
) -> Result<CellValue> {
    let (stmt, pairs) = cell_statement(quote, table_sql, req)?;
    run_cell_statement(s, req, stmt, &pairs, lit).await
}

/// [`sql_cell_value`] with the dialect's own quoting of a name (see
/// [`cell_statement_with`]).
pub async fn sql_cell_value_with<S: Session + ?Sized>(
    s: &mut S,
    req: &CellRequest,
    ident: &(dyn Fn(&str) -> String + Send + Sync),
    table_sql: &str,
    lit: KeyLiteral<'_>,
) -> Result<CellValue> {
    let (stmt, pairs) = cell_statement_with(ident, table_sql, req)?;
    run_cell_statement(s, req, stmt, &pairs, lit).await
}

/// `stmt` with the key bound, or written with `lit` where the driver
/// doesn't bind (`Unsupported`, which runs nothing).
async fn run_cell_statement<S: Session + ?Sized>(
    s: &mut S,
    req: &CellRequest,
    stmt: BoundStatement,
    pairs: &[(String, Value)],
    lit: KeyLiteral<'_>,
) -> Result<CellValue> {
    let mut out = QueryOutcome::default();
    match crate::values_up_to(limit(req.max_bytes), s.execute_bound(&stmt, 2, &mut out)).await {
        Err(Error::Unsupported(_)) => {
            let lits = pairs
                .iter()
                .map(|(c, v)| lit(c, v))
                .collect::<Result<Vec<_>>>()?;
            let text = stmt.render(|i| lits.get(i).cloned().unwrap_or_default());
            read_cell(s, &text, &req.column, req.max_bytes).await
        }
        Err(e) => Err(e),
        Ok(()) => take_cell(out, &req.column, req.max_bytes),
    }
}

/// A request whose names and key value carry every quote and escape
/// character (`'`, `"`, `` ` ``, `]`, `\`, `;`), plus a null key column:
/// each driver's injection test reads it.
#[doc(hidden)]
pub fn hostile_request() -> CellRequest {
    CellRequest {
        table: ObjectRef {
            kind: "table".into(),
            schema: Some("s\"1".into()),
            name: "t`2]".into(),
        },
        key: vec![
            ("k'3".into(), Value::String("a'b\"c\\d;e`]".into())),
            ("n".into(), Value::Null),
        ],
        column: "c\";--".into(),
        types: vec![],
        max_bytes: 1024,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::ParamValue;
    use crate::{ddl, ColumnInfo, DbObject, StatementResult};
    use serde_json::json;

    fn ready<T>(f: impl std::future::Future<Output = T>) -> T {
        let mut f = std::pin::pin!(f);
        match f
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
        {
            std::task::Poll::Ready(v) => v,
            std::task::Poll::Pending => panic!("pending"),
        }
    }

    fn with_key(key: Vec<(String, Value)>) -> CellRequest {
        CellRequest {
            key,
            ..hostile_request()
        }
    }

    fn outcome(columns: &[&str], rows: Vec<Vec<Value>>) -> QueryOutcome {
        QueryOutcome {
            results: vec![StatementResult {
                columns: columns
                    .iter()
                    .map(|c| ResultColumn {
                        name: c.to_string(),
                        ..Default::default()
                    })
                    .collect(),
                total_rows: rows.len() as u64,
                rows,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    /// A session whose `execute_bound` answers `Unsupported` (`bind`
    /// false) or a row whose cell is binary converted inside the call, and
    /// whose `execute` records the text and answers a row.
    struct Fake {
        bind: bool,
        texts: Vec<String>,
        /// The binary cut each run converted its cells under.
        caps: Vec<Option<usize>>,
    }

    #[async_trait::async_trait]
    impl Session for Fake {
        async fn server_version(&mut self) -> Result<String> {
            Ok(String::new())
        }
        async fn list_databases(&mut self) -> Result<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn columns(&mut self, _: &ObjectRef) -> Result<Vec<ColumnInfo>> {
            Ok(vec![])
        }
        async fn definition(&mut self, _: &ObjectRef) -> Result<Option<String>> {
            Ok(None)
        }
        fn browse_query(&self, _: &ObjectRef, _: u32) -> String {
            String::new()
        }
        async fn execute(&mut self, text: &str, _: usize, out: &mut QueryOutcome) -> Result<()> {
            self.caps.push(crate::binary_cap());
            self.texts.push(text.to_string());
            *out = outcome(&["c\";--"], vec![vec![json!("v")]]);
            Ok(())
        }
        async fn execute_bound(
            &mut self,
            _: &BoundStatement,
            _: usize,
            out: &mut QueryOutcome,
        ) -> Result<()> {
            self.caps.push(crate::binary_cap());
            if !self.bind {
                return Err(Error::Unsupported("no".into()));
            }
            *out = outcome(&["c"], vec![vec![crate::json_bytes(&[1, 2, 3, 4, 5])]]);
            Ok(())
        }
    }

    #[test]
    fn the_statement_quotes_names_and_binds_values() {
        let r = hostile_request();
        let (st, pairs) =
            cell_statement(Quote::Double, &table_sql(Quote::Double, &r.table), &r).unwrap();
        assert_eq!(
            st.numbered("$"),
            r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = $1 AND "n" IS NULL"#
        );
        assert_eq!(st.values, vec![ParamValue::Text("a'b\"c\\d;e`]".into())]);
        assert_eq!(pairs, vec![("k'3".to_string(), json!("a'b\"c\\d;e`]"))]);
        // The other quotes double their own character.
        let (st, _) =
            cell_statement(Quote::Bracket, &table_sql(Quote::Bracket, &r.table), &r).unwrap();
        assert_eq!(
            st.numbered("@P"),
            r#"SELECT [c";--] FROM [s"1].[t`2]]] WHERE [k'3] = @P1 AND [n] IS NULL"#
        );
        let (st, _) =
            cell_statement(Quote::Backtick, &table_sql(Quote::Backtick, &r.table), &r).unwrap();
        assert_eq!(
            st.numbered("?"),
            r#"SELECT `c";--` FROM `s"1`.`t``2]` WHERE `k'3` = ?1 AND `n` IS NULL"#
        );
    }

    #[test]
    fn numbers_and_booleans_bind_as_themselves() {
        let r = with_key(vec![("id".into(), json!(7)), ("ok".into(), json!(true))]);
        let (st, pairs) = cell_statement(Quote::Double, "t", &r).unwrap();
        assert_eq!(
            st.values,
            vec![ParamValue::Number("7".into()), ParamValue::Bool(true)]
        );
        assert_eq!(
            st.numbered("$"),
            r#"SELECT "c"";--" FROM t WHERE "id" = $1 AND "ok" = $2"#
        );
        assert_eq!(pairs.len(), 2);
    }

    #[test]
    fn an_empty_or_composite_key_reads_nothing() {
        assert!(matches!(
            cell_statement(Quote::Double, "t", &with_key(vec![])),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            cell_statement(
                Quote::Double,
                "t",
                &with_key(vec![("v".into(), json!([1, 2]))])
            ),
            Err(Error::Unsupported(_))
        ));
        assert!(matches!(
            cell_statement(
                Quote::Double,
                "t",
                &with_key(vec![("v".into(), json!({"a": 1}))])
            ),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn a_value_over_the_limit_comes_back_cut() {
        assert_eq!(
            cap_value(json!("0x0102030405"), 2),
            (json!("0x0102…"), true)
        );
        assert_eq!(cap_value(json!("0x0102…"), 8), (json!("0x0102…"), true));
        assert_eq!(cap_value(json!("0x0102"), 2), (json!("0x0102"), false));
        assert_eq!(cap_value(json!("añb"), 2), (json!("a"), true));
        assert_eq!(cap_value(json!("abc"), 3), (json!("abc"), false));
        assert_eq!(cap_value(json!(12), 1), (json!(12), false));
        assert_eq!(cap_value(Value::Null, 0), (Value::Null, false));
    }

    #[test]
    fn two_rows_are_an_error_and_none_is_not_found() {
        assert!(matches!(
            take_cell(
                outcome(&["c"], vec![vec![json!(1)], vec![json!(2)]]),
                "c",
                10
            ),
            Err(Error::Query(_))
        ));
        assert_eq!(
            take_cell(outcome(&["c"], vec![]), "c", 10).unwrap(),
            CellValue {
                value: Value::Null,
                found: false,
                truncated: false
            }
        );
        // A row past the limit the driver dropped: more than one too.
        let mut out = outcome(&["c"], vec![vec![json!(1)]]);
        out.results[0].truncated = true;
        assert!(matches!(take_cell(out, "c", 10), Err(Error::Query(_))));
        // The engine's error is the answer.
        let out = QueryOutcome {
            error: Some("no existe la tabla".into()),
            ..Default::default()
        };
        assert!(
            matches!(take_cell(out, "c", 10), Err(Error::Query(e)) if e == "no existe la tabla")
        );
    }

    #[test]
    fn nothing_back_is_not_found() {
        // Engines that name columns from what they found (a document store,
        // Firebird's client) answer no row with no columns, or with rows
        // that hold no cell (an item without the attribute).
        let none = CellValue::default();
        assert_eq!(take_cell(outcome(&[], vec![]), "c", 10).unwrap(), none);
        assert_eq!(
            take_cell(outcome(&[], vec![vec![]]), "c", 10).unwrap(),
            none
        );
        assert_eq!(take_cell(QueryOutcome::default(), "c", 10).unwrap(), none);
        // A row with cells but no columns is still a read that went wrong.
        assert!(matches!(
            take_cell(outcome(&[], vec![vec![json!(1)]]), "c", 10),
            Err(Error::Query(_))
        ));
    }

    #[test]
    fn the_column_is_found_by_name_or_alone() {
        assert_eq!(
            take_cell(
                outcome(&["_id", "B"], vec![vec![json!(1), json!("x")]]),
                "b",
                10
            )
            .unwrap()
            .value,
            json!("x")
        );
        assert_eq!(
            take_cell(outcome(&["value"], vec![vec![json!("y")]]), "field", 10)
                .unwrap()
                .value,
            json!("y")
        );
        assert!(take_cell(
            outcome(&["a", "b"], vec![vec![json!(1), json!(2)]]),
            "c",
            10
        )
        .is_err());
        // The exact name wins over a case-insensitive one.
        assert_eq!(
            take_cell(
                outcome(&["B", "b"], vec![vec![json!(1), json!(2)]]),
                "b",
                10
            )
            .unwrap()
            .value,
            json!(2)
        );
    }

    #[test]
    fn a_driver_that_does_not_bind_gets_its_literals() {
        let r = hostile_request();
        let mut fake = Fake {
            bind: false,
            texts: vec![],
            caps: vec![],
        };
        let lit: KeyLiteral = &|_, v| Ok(ddl::sql_literal(&ddl::SqlFlavor::ansi(), v));
        let v = ready(sql_cell_value(
            &mut fake,
            &r,
            Quote::Double,
            &table_sql(Quote::Double, &r.table),
            lit,
        ))
        .unwrap();
        assert_eq!(
            fake.texts,
            [r#"SELECT "c"";--" FROM "s""1"."t`2]" WHERE "k'3" = 'a''b"c\d;e`]' AND "n" IS NULL"#]
        );
        assert_eq!((v.value, v.found), (json!("v"), true));
        // A literal the engine can't write is the answer: nothing runs.
        let mut fake = Fake {
            bind: false,
            texts: vec![],
            caps: vec![],
        };
        let refuse: KeyLiteral = &|c, _| Err(Error::Unsupported(format!("no escribo {c}")));
        assert!(ready(sql_cell_value(&mut fake, &r, Quote::Double, "t", refuse)).is_err());
        assert!(fake.texts.is_empty());
    }

    #[test]
    fn a_bound_read_converts_cells_up_to_the_limit() {
        let r = hostile_request();
        let mut fake = Fake {
            bind: true,
            texts: vec![],
            caps: vec![],
        };
        let lit: KeyLiteral = &|_, v| Ok(ddl::sql_literal(&ddl::SqlFlavor::ansi(), v));
        let v = ready(sql_cell_value(
            &mut fake,
            &CellRequest { max_bytes: 2, ..r },
            Quote::Double,
            "t",
            lit,
        ))
        .unwrap();
        assert_eq!(
            (v.value, v.truncated, v.found),
            (json!("0x0102…"), true, true)
        );
        assert!(fake.texts.is_empty());
    }

    /// Review of #310: the limit came from the caller as it was, so a
    /// remote client's `u64::MAX` lifted the binary cut and a 300 MiB BLOB
    /// came back as hex past the plugin protocol's frame, dropping the
    /// host's channel. Whatever is asked, a read converts its cells under
    /// 1 byte to 128 MiB.
    #[test]
    fn the_limit_is_held_under_128_mib() {
        assert_eq!(clamp_limit(u64::MAX), MAX_CELL_BYTES);
        assert_eq!(MAX_CELL_BYTES, 128 << 20);
        assert_eq!((clamp_limit(0), clamp_limit(5)), (1, 5));
        let lit: KeyLiteral = &|_, v| Ok(ddl::sql_literal(&ddl::SqlFlavor::ansi(), v));
        for bind in [true, false] {
            let mut fake = Fake {
                bind,
                texts: vec![],
                caps: vec![],
            };
            let r = CellRequest {
                max_bytes: u64::MAX,
                ..hostile_request()
            };
            ready(sql_cell_value(&mut fake, &r, Quote::Double, "t", lit)).unwrap();
            assert!(!fake.caps.is_empty());
            assert!(
                fake.caps.iter().all(|c| *c == Some(128 << 20)),
                "{bind}: {:?}",
                fake.caps
            );
        }
        let mut fake = Fake {
            bind: false,
            texts: vec![],
            caps: vec![],
        };
        ready(read_cell(&mut fake, "SELECT 1", "c", u64::MAX)).unwrap();
        assert_eq!(fake.caps, vec![Some(128 << 20)]);
        // A text is cut at the clamped limit too.
        assert_eq!(cap_value(json!("ab"), 0), (json!("a"), true));
    }

    /// Review of #310: a file loaded past an engine's limit on a statement
    /// was sent and failed there. A line of the script (where a loaded
    /// value goes whole, as hex) past `max` is refused before, naming the
    /// limit; many small statements pass.
    #[test]
    fn a_statement_past_the_engines_limit_is_refused() {
        let big = format!("UPDATE t SET b = X'{}' WHERE id = 1;", "AB".repeat(600_000));
        let e = fits_statement_limit(big, 1_000_000, "Motor", "1 MB").unwrap_err();
        let Error::Unsupported(m) = e else {
            panic!("{e:?}")
        };
        assert!(
            m.contains("Motor") && m.contains("1 MB") && m.contains("1.1 MiB"),
            "{m}"
        );
        let many = "UPDATE t SET a = 'x' WHERE id = 1;\n".repeat(50_000);
        assert_eq!(
            fits_statement_limit(many.clone(), 1_000_000, "Motor", "1 MB").unwrap(),
            many
        );
    }

    #[test]
    fn cell_shapes_read_with_missing_and_extra_fields() {
        let v: CellValue = serde_json::from_str(r#"{"value":"x","found":true,"size":9}"#).unwrap();
        assert_eq!((v.value, v.found, v.truncated), (json!("x"), true, false));
        let r: CellRequest = serde_json::from_str(
            r#"{"table":{"kind":"table","schema":null,"name":"t"},"key":[["id",1]],"column":"c","max_bytes":5}"#,
        )
        .unwrap();
        assert!(r.types.is_empty());
        assert_eq!(r.key, vec![("id".to_string(), json!(1))]);
        // An older reader of the reply (only `value`) reads a newer one.
        #[derive(Deserialize)]
        struct Old {
            value: Value,
        }
        let old: Old = serde_json::from_value(
            serde_json::to_value(CellValue {
                value: json!("0x00"),
                found: true,
                truncated: true,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(old.value, json!("0x00"));
    }
}
