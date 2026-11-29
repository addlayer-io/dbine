//! LanceDB, the embedded vector database: a connection is a directory (or an
//! object-store URI) of Lance tables, or LanceDB Cloud / Enterprise.
//!
//! The console speaks LanceDB SQL, the DataFusion dialect LanceDB
//! Enterprise runs (see `query` and `stmt`): LanceDB itself offers SQL, its
//! `fts()` table function and the `ORDER BY distance(…) LIMIT k` form of
//! vector search, and its Rust crate ships the DataFusion table provider and
//! `fts()` those run on. A row is a row of the table; a vector column is a
//! fixed-size list, marked with its `VectorMeta`.

use dbine_driver::{
    kinds, Capabilities, ColumnInfo, ConnectionConfig, CreateTemplate, DbObject, DdlParts,
    DesignerSpec, Driver, DriverInfo, Error, Family, Language, ObjectKindInfo, ObjectRef,
    QueryOutcome, Result, ResultColumn, RowChange, ScriptDefaults, ScriptError, ScriptMode,
    Session, TableSchema, TlsSupport,
};
use futures::StreamExt;
use std::sync::{Arc, OnceLock};

mod arrow_cells;
pub mod cells;
pub mod config;
pub mod ddl;
mod delta;
pub mod edit;
mod exec;
pub mod index;
pub mod namespace;
pub mod query;
mod schema;
pub mod stmt;
pub mod sync;
pub mod table;
mod transfer;
pub mod types;
pub mod vsearch;

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    vec![Arc::new(LanceDb)]
}

struct LanceDb;

fn info() -> &'static DriverInfo {
    static INFO: OnceLock<DriverInfo> = OnceLock::new();
    INFO.get_or_init(|| DriverInfo {
        // A directory has no TLS; s3:// and db:// URIs are HTTPS, verified.
        tls: TlsSupport::InUrl,
        tls_port: None,
        id: "lancedb",
        name: "LanceDB",
        family: Family::Search,
        language: Language::Sql,
        dialect: "standard",
        default_port: 0,
        fields: config::fields(),
        // The root and the namespaces below it (see `namespace`).
        databases_label: "Namespaces",
        has_schemas: false,
        object_kinds: vec![ObjectKindInfo::tables()],
    })
}

pub const QUERY_HELP: &str = "LanceDB SQL (DataFusion), el de LanceDB Enterprise; en una base local DBine lo planifica con DataFusion sobre las tablas Lance.\n\
  SELECT * FROM docs WHERE categoria = 'a' LIMIT 10\n\
Búsqueda vectorial (la de LanceDB, con su índice): ORDER BY distance(<columna>, [vector], 'opciones') LIMIT k\n\
  SELECT id, _distance FROM docs ORDER BY distance(vector, [0.1, 0.2, 0.3], 'metric=cosine,nprobes=20') LIMIT 5\n\
  opciones: metric=l2|cosine|dot|hamming, nprobes, refine_factor, ef, use_index=false (recorrido completo); el WHERE filtra antes de buscar.\n\
Texto completo: SELECT * FROM fts('docs', '{\"match\": {\"column\": \"texto\", \"terms\": \"gato\"}}')\n\
Por fila: distance(), exact_distance(), cosine_distance(), inner_product().\n\
Datos: INSERT INTO docs VALUES (1, 'a', [0.1, 0.2, 0.3]); UPDATE docs SET n = n + 1 WHERE id = 1; DELETE FROM docs WHERE id = 1\n\
Tablas: CREATE TABLE docs (id BIGINT NOT NULL, texto VARCHAR, vector FLOAT[3], PRIMARY KEY (id)); CREATE TABLE b AS SELECT …; CREATE TABLE b CLONE docs [AT <versión> | AT TAG '<tag>']; DROP TABLE docs\n\
  ALTER TABLE docs ADD COLUMN c INT | ADD COLUMN c AS <expresión> | DROP COLUMN c | RENAME COLUMN a TO b | ALTER COLUMN c TYPE BIGINT | ALTER COLUMN c DROP NOT NULL | SET UNENFORCED PRIMARY KEY (id)\n\
Índices: CREATE INDEX vidx ON docs (vector) USING IVF_HNSW_SQ WITH (metric = 'cosine', m = 16, ef_construction = 150); USING IVF_PQ, IVF_FLAT, BTREE, BITMAP, LABEL_LIST, FTS…; DROP INDEX vidx ON docs\n\
Vectores: FLOAT[n] (float32), FLOAT16[n], DOUBLE[n] y UTINYINT[n] (binarios, distancia hamming).";

#[dbine_driver::async_trait]
impl Driver for LanceDb {
    fn info(&self) -> &DriverInfo {
        info()
    }

    fn query_help(&self) -> &'static str {
        QUERY_HELP
    }

    /// One statement per call; the session keeps nothing between them.
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::PerStatement
    }

    /// LanceDB has no transactions: each statement commits a version, so a
    /// script stops at the first error.
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults::for_language(Language::Sql)
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            vectors: true,
            // Namespaces (see `namespace`).
            create_database: true,
            drop_database: true,
            ..Capabilities::default()
        }
    }

    /// Columns with LanceDB's types (vectors `FLOAT[n]`…), the unenforced
    /// primary key, and vector, scalar and full-text indexes (see [`ddl`]).
    fn designer(&self) -> Option<DesignerSpec> {
        Some(ddl::designer())
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        vec![CreateTemplate {
            kind: kinds::TABLE,
            label: "Nueva tabla (script)",
            template: "-- Una tabla con un vector, su índice y uno de texto completo.\n\
CREATE TABLE \"{name}\" (\n    id BIGINT NOT NULL,\n    texto VARCHAR,\n    vector FLOAT[768],\n    PRIMARY KEY (id)\n);\n\
CREATE INDEX vector_idx ON \"{name}\" (vector) USING IVF_HNSW_SQ WITH (metric = 'cosine');\n\
CREATE INDEX texto_idx ON \"{name}\" (texto) USING FTS;\n"
                .into(),
        }]
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        ddl::table_ddl(table, parts)
    }

    /// Columns added, dropped and retyped in place, indexes made again (see
    /// [`sync`]).
    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        sync::sync_script(changes)
    }

    /// Vectors as array literals (see [`edit`]).
    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        Ok(edit::insert_script(target, columns, &[], rows))
    }

    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        Ok(edit::insert_script(target, &names, columns, rows))
    }

    fn update_script(&self, target: &ObjectRef, changes: &[RowChange]) -> Result<String> {
        Ok(edit::update_script(target, changes, &[]))
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[RowChange],
        types: &[ResultColumn],
    ) -> Result<String> {
        Ok(edit::update_script(target, changes, types))
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        Ok(edit::delete_script(target, keys, &[]))
    }

    fn delete_script_typed(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
        types: &[ResultColumn],
    ) -> Result<String> {
        Ok(edit::delete_script(target, keys, types))
    }

    /// LanceDB's `add`, a commit every `commit_rows` (see [`transfer`]).
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// `add`, `merge_insert` and `delete` (see [`transfer`]).
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        dbine_driver::WriteMode::ALL.to_vec()
    }

    /// Insert, Update and Upsert are one commit; Replace says it isn't.
    fn atomic_writes(&self) -> bool {
        true
    }

    /// Hash buckets of the key, summed while LanceDB scans (see [`delta`]).
    fn supports_delta(&self) -> bool {
        true
    }

    fn delta_filter(&self, spec: &dbine_driver::DeltaSpec, buckets: &[i64]) -> Result<String> {
        delta::filter_text(spec, buckets)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let ns = namespace::path_of(database)?;
        let (db, place, uri) = config::open(cfg).await?;
        if !namespace::exists(&db, &ns).await? {
            return Err(Error::Connect(format!(
                "No existe el namespace «{}».",
                namespace::name_of(&ns)
            )));
        }
        let server_sql = place == config::Place::Remote
            && cfg
                .option("sql_host_override")
                .is_some_and(|h| !h.trim().is_empty());
        Ok(Box::new(LanceSession {
            db,
            ns,
            place,
            uri,
            read_only: cfg.read_only,
            server_sql,
        }))
    }
}

pub struct LanceSession {
    pub(crate) db: lancedb::Connection,
    /// The session's namespace (empty: the root, «default»).
    pub(crate) ns: Vec<String>,
    pub(crate) place: config::Place,
    #[allow(dead_code)]
    pub(crate) uri: String,
    pub(crate) read_only: bool,
    /// LanceDB Enterprise with its Flight SQL endpoint: queries run there.
    pub(crate) server_sql: bool,
}

impl LanceSession {
    pub(crate) async fn table_names(&self) -> Result<Vec<String>> {
        self.db
            .table_names()
            .namespace(self.ns.clone())
            .execute()
            .await
            .map_err(query::lance_err)
    }

    /// A table by the name a statement or the explorer gives.
    pub(crate) async fn open(&self, name: &str) -> Result<lancedb::Table> {
        let names = self.table_names().await?;
        let real = query::resolve_name(&names, name)
            .ok_or_else(|| Error::Query(format!("No existe la tabla «{name}».")))?;
        self.db
            .open_table(&real)
            .namespace(self.ns.clone())
            .execute()
            .await
            .map_err(query::lance_err)
    }

    /// The batches of a query as a result set; without a sink (an export)
    /// the stream stops once the rows past `max_rows` are known to exist.
    pub(crate) async fn push_stream<S, E>(
        mut stream: S,
        schema: &lancedb::arrow::arrow_schema::Schema,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()>
    where
        S: futures::Stream<Item = std::result::Result<lancedb::arrow::arrow_array::RecordBatch, E>>
            + Unpin,
        E: std::fmt::Display,
    {
        out.begin_result(cells::result_columns(schema));
        while let Some(batch) = stream.next().await {
            let batch = batch.map_err(|e| Error::Query(e.to_string()))?;
            for row in cells::rows(&batch) {
                out.push_row(row, max_rows);
            }
            let full = out.results.last().is_some_and(|r| r.truncated);
            if full && out.sink.is_none() {
                break;
            }
        }
        Ok(())
    }
}

#[dbine_driver::async_trait]
impl Session for LanceSession {
    async fn server_version(&mut self) -> Result<String> {
        Ok(config::version_text(&self.place))
    }

    /// The root, «default», and its namespaces (see `namespace`).
    async fn list_databases(&mut self) -> Result<Vec<String>> {
        self.namespace_names().await
    }

    /// A namespace, below the root or another one (`sales/eu`).
    async fn create_database(&mut self, name: &str) -> Result<()> {
        self.create_namespace(name).await
    }

    /// A namespace with its tables and the namespaces below it.
    async fn drop_database(&mut self, name: &str) -> Result<()> {
        self.drop_namespace(name).await
    }

    async fn list_objects(&mut self) -> Result<Vec<DbObject>> {
        let mut names = self.table_names().await?;
        names.sort_by_key(|n| n.to_lowercase());
        Ok(names
            .into_iter()
            .map(|name| DbObject {
                kind: kinds::TABLE.into(),
                schema: None,
                name,
                parent: None,
            })
            .collect())
    }

    async fn columns(&mut self, obj: &ObjectRef) -> Result<Vec<ColumnInfo>> {
        let t = self.open(&obj.name).await?;
        let schema = t.schema().await.map_err(query::lance_err)?;
        Ok(table::columns(&schema))
    }

    async fn definition(&mut self, obj: &ObjectRef) -> Result<Option<String>> {
        let t = self.open(&obj.name).await?;
        let schema = t.schema().await.map_err(query::lance_err)?;
        let indexes = table::indexes(&t).await?;
        Ok(Some(table::definition(t.name(), &schema, &indexes)))
    }

    fn browse_query(&self, obj: &ObjectRef, limit: u32) -> String {
        format!(
            "SELECT * FROM {} LIMIT {limit}",
            dbine_driver::sql::quote_ident(dbine_driver::sql::Quote::Double, &obj.name)
        )
    }

    async fn execute(&mut self, text: &str, max_rows: usize, out: &mut QueryOutcome) -> Result<()> {
        let units = dbine_driver::sql::split_script(text, &dbine_driver::ScriptDialect::generic());
        if units.is_empty() {
            return Err(Error::Query(
                "No hay ninguna sentencia para ejecutar.".into(),
            ));
        }
        let many = units.len() > 1;
        for u in &units {
            if let Err(e) = self.run_statement(&u.text, max_rows, out).await {
                return Err(if many {
                    Error::from(
                        ScriptError::new(e.to_string())
                            .at_offset(u.start)
                            .at_line(u.line),
                    )
                } else {
                    e
                });
            }
        }
        Ok(())
    }

    /// Every table with its columns, primary key and indexes (see
    /// [`table`]).
    async fn database_schema(&mut self) -> Result<Vec<TableSchema>> {
        self.schema_of_all().await
    }

    /// From the manifest: LanceDB counts a table's rows without reading
    /// them.
    async fn row_estimates(&mut self) -> Result<Vec<dbine_driver::stats::RowEstimate>> {
        self.row_counts().await
    }

    async fn read_batches(
        &mut self,
        spec: &dbine_driver::ReadSpec,
        sink: dbine_driver::BatchSinkRef,
    ) -> Result<u64> {
        self.transfer_read(spec, sink).await
    }

    async fn bulk_load(
        &mut self,
        spec: &dbine_driver::LoadSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<u64> {
        self.transfer_load(spec, columns, source, progress).await
    }

    async fn write_rows(
        &mut self,
        spec: &dbine_driver::WriteSpec,
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::WriteResult> {
        self.transfer_write(spec, columns, source, progress).await
    }

    /// LanceDB gives no key range without scanning the column: the sync
    /// groups by hash.
    async fn key_range(
        &mut self,
        _table: &ObjectRef,
        _column: &str,
    ) -> Result<Option<(i64, i64, u64)>> {
        Err(Error::Unsupported(
            "LanceDB no da el menor ni el mayor valor de una clave sin leer la columna entera"
                .into(),
        ))
    }

    async fn delta_summary(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
    ) -> Result<Vec<dbine_driver::BucketSum>> {
        self.delta_summary_of(spec).await
    }

    async fn delta_apply(
        &mut self,
        spec: &dbine_driver::DeltaSpec,
        buckets: &[i64],
        columns: &[dbine_driver::TransferColumn],
        source: &mut dyn dbine_driver::BatchSource,
        progress: dbine_driver::transfer::Progress<'_>,
    ) -> Result<dbine_driver::DeltaResult> {
        self.delta_apply_to(spec, buckets, columns, source, progress)
            .await
    }

    /// Every statement goes to DataFusion's planner with DDL, DML and
    /// statements refused (`query::read_options`), which checks the whole
    /// plan before anything runs, over LanceDB's table provider and
    /// functions that only read. The console's own statements (and its
    /// LanceDB calls that write) aren't reachable from here: a path that
    /// can't write (see `exec::read_only_query`).
    async fn run_read_only(
        &mut self,
        text: &str,
        max_rows: usize,
        out: &mut QueryOutcome,
    ) -> Result<()> {
        let units = dbine_driver::sql::split_script(text, &dbine_driver::ScriptDialect::generic());
        if units.is_empty() {
            return Err(Error::Query(
                "No hay ninguna sentencia para ejecutar.".into(),
            ));
        }
        for u in &units {
            self.read_only_query(&u.text, max_rows, out).await?;
        }
        Ok(())
    }
}
