//! Running one console statement (see `stmt`): queries and INSERT through
//! DataFusion (or LanceDB Enterprise's own SQL), everything else through the
//! LanceDB call that does it.

use crate::query::{self, lance_err};
use crate::stmt::{self, AlterOp, CloneAt, ColumnSpec, Stmt};
use crate::LanceSession;
use dbine_driver::{Error, QueryOutcome, Result};
use futures::TryStreamExt;
use lancedb::arrow::arrow_array::{RecordBatch, RecordBatchIterator, RecordBatchReader};
use lancedb::arrow::arrow_schema::{Field, Schema};
use lancedb::database::CreateTableMode;
use lancedb::table::{ColumnAlteration, NewColumnTransform};
use std::sync::Arc;

fn field(c: &ColumnSpec) -> Field {
    Field::new(&c.name, c.data_type.clone(), c.nullable)
}

fn done(out: &mut QueryOutcome, n: u64, tag: &str) {
    out.push_affected(n);
    if let Some(r) = out.results.last_mut() {
        r.tag = Some(tag.to_string());
    }
}

pub fn read_only_refusal(text: &str) -> Error {
    let first: String = text
        .split_whitespace()
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    Error::Query(format!(
        "Conexión de solo lectura: se bloqueó «{first}…». Solo se permiten consultas (SELECT, WITH, VALUES, EXPLAIN, DESCRIBE, SHOW)."
    ))
}

/// Whether the planner's error is its refusal of what the read options
/// don't allow (or of a write it can't plan), as against a mistake in a
/// query: only the message depends on it.
fn planner_refused(e: &Error, text: &str) -> bool {
    let m = e.to_string();
    // A write inside a CTE or a subquery: "Query INSERT INTO … not
    // implemented yet".
    let up = m.to_ascii_uppercase();
    let nested = [
        "QUERY INSERT",
        "QUERY UPDATE",
        "QUERY DELETE",
        "QUERY MERGE",
    ]
    .iter()
    .any(|w| up.contains(w));
    nested
        || m.contains("DDL not supported")
        || m.contains("DML not supported")
        || m.contains("Statement not supported")
        || stmt::parse(text).map_or(true, |s| s.writes())
}

impl LanceSession {
    /// The MCP and assistant read (`Session::run_read_only`): the statement
    /// goes to DataFusion's planner with the read options, whatever it is.
    /// The planner checks the whole plan (subqueries and `EXPLAIN`'s inner
    /// plan too) and refuses DDL, DML, `COPY` and statements before
    /// anything runs; the console's LanceDB calls that write aren't called
    /// from here. Always planned here, even with LanceDB Enterprise's SQL
    /// server.
    pub(crate) async fn read_only_query(
        &mut self,
        text: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let stream = match query::run(&self.db, &self.ns, text, query::read_options()).await {
            Ok(s) => s,
            Err(e) if planner_refused(&e, text) => return Err(read_only_refusal(text)),
            Err(e) => return Err(e),
        };
        let schema = stream.schema();
        Self::push_stream(stream, &schema, max_rows, out).await
    }

    /// Runs one console statement.
    pub(crate) async fn run_statement(
        &mut self,
        text: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let s = stmt::parse(text).map_err(Error::Query)?;
        if self.read_only && s.writes() {
            return Err(read_only_refusal(text));
        }
        match s {
            Stmt::Query => {
                if self.server_sql {
                    return self.server_query(text, max_rows, out).await;
                }
                let stream = query::run(&self.db, &self.ns, text, query::read_options()).await?;
                let schema = stream.schema();
                Self::push_stream(stream, &schema, max_rows, out).await
            }
            Stmt::Insert => {
                if self.server_sql {
                    return self.server_query(text, max_rows, out).await;
                }
                let stream = query::run(&self.db, &self.ns, text, query::insert_options()).await?;
                let batches: Vec<RecordBatch> =
                    stream.try_collect().await.map_err(query::df_err)?;
                let n = batches
                    .first()
                    .and_then(|b| b.columns().first().cloned())
                    .and_then(|c| {
                        lancedb::arrow::arrow_cast::cast(
                            &c,
                            &lancedb::arrow::arrow_schema::DataType::UInt64,
                        )
                        .ok()
                    })
                    .and_then(|c| {
                        c.as_any()
                            .downcast_ref::<lancedb::arrow::arrow_array::UInt64Array>()
                            .map(|a| a.iter().flatten().sum::<u64>())
                    })
                    .unwrap_or(0);
                done(out, n, "INSERT");
                Ok(())
            }
            Stmt::Update { table, set, filter } => {
                let t = self.open(&table).await?;
                let schema = t.schema().await.map_err(lance_err)?;
                let mut u = t.update();
                if let Some(f) = filter {
                    u = u.only_if(f);
                }
                for (col, expr) in set {
                    let real = query::resolve_field(&schema, &col)
                        .map(|f| f.name().clone())
                        .ok_or_else(|| Error::Query(format!("No existe la columna «{col}».")))?;
                    u = u.column(real, expr);
                }
                let r = u.execute().await.map_err(lance_err)?;
                done(out, r.rows_updated, "UPDATE");
                Ok(())
            }
            Stmt::Delete { table, filter } => {
                let t = self.open(&table).await?;
                let r = t
                    .delete(filter.as_deref().unwrap_or("true"))
                    .await
                    .map_err(lance_err)?;
                done(out, r.num_deleted_rows, "DELETE");
                Ok(())
            }
            Stmt::CreateTable {
                name,
                if_not_exists,
                columns,
                primary_key,
            } => {
                let names = self.table_names().await?;
                if names.contains(&name) {
                    if if_not_exists {
                        out.info(format!("La tabla «{name}» ya existe."));
                        done(out, 0, "CREATE TABLE");
                        return Ok(());
                    }
                    return Err(Error::Query(format!("Ya existe la tabla «{name}».")));
                }
                let schema = Arc::new(Schema::new(columns.iter().map(field).collect::<Vec<_>>()));
                let t = self
                    .db
                    .create_empty_table(&name, schema)
                    .namespace(self.ns.clone())
                    .execute()
                    .await
                    .map_err(lance_err)?;
                if !primary_key.is_empty() {
                    t.set_unenforced_primary_key(primary_key)
                        .await
                        .map_err(lance_err)?;
                }
                done(out, 0, "CREATE TABLE");
                Ok(())
            }
            Stmt::CreateTableAs {
                name,
                if_not_exists,
                query: sql,
            } => {
                let stream = query::run(&self.db, &self.ns, &sql, query::read_options()).await?;
                let schema = stream.schema();
                let batches: Vec<RecordBatch> =
                    stream.try_collect().await.map_err(query::df_err)?;
                let n: u64 = batches.iter().map(|b| b.num_rows() as u64).sum();
                let reader: Box<dyn RecordBatchReader + Send> = Box::new(RecordBatchIterator::new(
                    batches.into_iter().map(Ok),
                    schema,
                ));
                let mut b = self
                    .db
                    .create_table(&name, reader)
                    .namespace(self.ns.clone());
                if if_not_exists {
                    b = b.mode(CreateTableMode::exist_ok(|r| r));
                }
                b.execute().await.map_err(lance_err)?;
                done(out, n, "CREATE TABLE");
                Ok(())
            }
            Stmt::CloneTable { name, source, at } => {
                if !self.ns.is_empty() && self.place != crate::config::Place::Remote {
                    return Err(Error::Unsupported(
                        "En una carpeta o un bucket, LanceDB clona tablas solo en la raíz («default»), no dentro de un namespace. Una copia aquí: CREATE TABLE <nueva> AS SELECT * FROM <tabla>."
                            .into(),
                    ));
                }
                let src = self.open(&source).await?;
                let uri = src.uri().await.map_err(lance_err)?;
                let mut b = self
                    .db
                    .clone_table(&name, uri)
                    .target_namespace(self.ns.clone())
                    .is_shallow(true);
                match at {
                    Some(CloneAt::Version(v)) => b = b.source_version(v),
                    Some(CloneAt::Tag(tag)) => b = b.source_tag(tag),
                    None => {}
                }
                b.execute().await.map_err(lance_err)?;
                done(out, 0, "CREATE TABLE");
                Ok(())
            }
            Stmt::DropTable { name, if_exists } => {
                let names = self.table_names().await?;
                let Some(real) = query::resolve_name(&names, &name) else {
                    if if_exists {
                        done(out, 0, "DROP TABLE");
                        return Ok(());
                    }
                    return Err(Error::Query(format!("No existe la tabla «{name}».")));
                };
                self.db
                    .drop_table(&real, &self.ns)
                    .await
                    .map_err(lance_err)?;
                done(out, 0, "DROP TABLE");
                Ok(())
            }
            Stmt::AlterTable { name, ops } => {
                let mut t = self.open(&name).await?;
                for op in ops {
                    t = self.alter(t, op).await?;
                }
                done(out, 0, "ALTER TABLE");
                Ok(())
            }
            Stmt::CreateIndex {
                name,
                table,
                columns,
                using,
                with,
                if_not_exists,
            } => {
                let t = self.open(&table).await?;
                if if_not_exists {
                    if let Some(n) = &name {
                        let existing = t.list_indices().await.map_err(lance_err)?;
                        if existing.iter().any(|i| &i.name == n) {
                            out.info(format!("El índice «{n}» ya existe."));
                            done(out, 0, "CREATE INDEX");
                            return Ok(());
                        }
                    }
                }
                let schema = t.schema().await.map_err(lance_err)?;
                let cols: Vec<String> = columns
                    .iter()
                    .map(|c| {
                        query::resolve_field(&schema, c)
                            .map(|f| f.name().clone())
                            .ok_or_else(|| Error::Query(format!("No existe la columna «{c}».")))
                    })
                    .collect::<Result<_>>()?;
                let index = crate::index::builder(using.as_deref(), &with)?;
                let mut b = t.create_index(&cols, index);
                if let Some(n) = name {
                    b = b.name(n);
                }
                b.execute().await.map_err(lance_err)?;
                done(out, 0, "CREATE INDEX");
                Ok(())
            }
            Stmt::DropIndex { name, table } => {
                let t = self.open(&table).await?;
                t.drop_index(&name).await.map_err(lance_err)?;
                done(out, 0, "DROP INDEX");
                Ok(())
            }
            Stmt::Optimize { table, what } => {
                let t = self.open(&table).await?;
                out.info(crate::maint::optimize(&t, &what).await?);
                done(out, 0, "OPTIMIZE");
                Ok(())
            }
            Stmt::CreateTag {
                table,
                tag,
                version,
            } => {
                let t = self.open(&table).await?;
                let v = crate::maint::create_tag(&t, &tag, version).await?;
                out.info(format!(
                    "La etiqueta «{tag}» nombra la versión {v} de «{}».",
                    t.name()
                ));
                done(out, 0, "CREATE TAG");
                Ok(())
            }
            Stmt::DropTag { table, tag } => {
                let t = self.open(&table).await?;
                crate::maint::drop_tag(&t, &tag).await?;
                done(out, 0, "DROP TAG");
                Ok(())
            }
            Stmt::Restore { table, to } => {
                let t = self.open(&table).await?;
                let v = crate::maint::restore(&t, &to).await?;
                let from = match &to {
                    CloneAt::Version(n) => format!("la versión {n}"),
                    CloneAt::Tag(tag) => format!("la etiqueta «{tag}»"),
                };
                out.info(format!(
                    "«{}» quedó como en {from}, en la versión nueva {v}; las anteriores siguen en su historia.",
                    t.name()
                ));
                done(out, 0, "RESTORE");
                Ok(())
            }
        }
    }

    /// One ALTER TABLE operation; a rename gives the table back by its new
    /// name for the next one.
    async fn alter(&self, t: lancedb::Table, op: AlterOp) -> Result<lancedb::Table> {
        let schema = t.schema().await.map_err(lance_err)?;
        let column = |c: &str| -> Result<String> {
            query::resolve_field(&schema, c)
                .map(|f| f.name().clone())
                .ok_or_else(|| Error::Query(format!("No existe la columna «{c}».")))
        };
        match op {
            AlterOp::AddColumn(c) => {
                let s = Arc::new(Schema::new(vec![field(&c)]));
                t.add_columns()
                    .transform(NewColumnTransform::AllNulls(s))
                    .execute()
                    .await
                    .map_err(lance_err)?;
            }
            AlterOp::AddColumnAs { name, expr } => {
                t.add_columns()
                    .transform(NewColumnTransform::SqlExpressions(vec![(name, expr)]))
                    .execute()
                    .await
                    .map_err(lance_err)?;
            }
            AlterOp::DropColumn(c) => {
                let c = column(&c)?;
                t.drop_columns(&[c.as_str()]).await.map_err(lance_err)?;
            }
            AlterOp::RenameColumn { from, to } => {
                let mut a = ColumnAlteration::new(column(&from)?);
                a.rename = Some(to);
                t.alter_columns(&[a]).await.map_err(lance_err)?;
            }
            AlterOp::SetType {
                column: c,
                data_type,
            } => {
                let mut a = ColumnAlteration::new(column(&c)?);
                a.data_type = Some(data_type);
                t.alter_columns(&[a]).await.map_err(lance_err)?;
            }
            AlterOp::DropNotNull(c) => {
                let mut a = ColumnAlteration::new(column(&c)?);
                a.nullable = Some(true);
                t.alter_columns(&[a]).await.map_err(lance_err)?;
            }
            AlterOp::SetNotNull(c) => {
                let mut a = ColumnAlteration::new(column(&c)?);
                a.nullable = Some(false);
                t.alter_columns(&[a]).await.map_err(lance_err)?;
            }
            AlterOp::RenameTable(to) => {
                if self.place != crate::config::Place::Remote {
                    return Err(Error::Unsupported(
                        "LanceDB no renombra tablas en una carpeta ni en un bucket: solo LanceDB Cloud y Enterprise lo hacen. Una copia con otro nombre: CREATE TABLE <nueva> CLONE <tabla>."
                            .into(),
                    ));
                }
                let from = t.name().to_string();
                self.db
                    .rename_table(&from, &to, &self.ns, &self.ns)
                    .await
                    .map_err(lance_err)?;
                return self.open(&to).await;
            }
            AlterOp::Config(change) => crate::maint::change_config(&t, &change).await?,
            AlterOp::Metadata(change) => crate::maint::change_metadata(&t, &change).await?,
            AlterOp::SetPrimaryKey(cols) => {
                let cols: Vec<String> = cols.iter().map(|c| column(c)).collect::<Result<_>>()?;
                t.set_unenforced_primary_key(cols)
                    .await
                    .map_err(lance_err)?;
            }
        }
        Ok(t)
    }

    /// A statement for LanceDB Enterprise's SQL engine.
    async fn server_query(
        &self,
        text: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let q = self
            .db
            .execute_query_async(text)
            .execute()
            .await
            .map_err(lance_err)?;
        let stream = q.reader().await.map_err(lance_err)?;
        let schema = stream.schema();
        Self::push_stream(stream, &schema, max_rows, out).await
    }
}
