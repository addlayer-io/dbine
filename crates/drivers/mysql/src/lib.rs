//! MySQL and the engines that speak its protocol (MariaDB, TiDB,
//! OceanBase, SingleStore, StarRocks, Doris, Databend, Manticore Search,
//! GreptimeDB) and the managed services built on them (Amazon Aurora
//! MySQL, Cloud SQL for MySQL, VeloDB), through mysql_async on a single connection (no pool).
//! Catalog queries use the text protocol with escaped literals because
//! several of these engines don't support prepared statements.

mod backup;
mod blocking;
mod cells;
/// Cloud sign-in (AWS IAM, Google Cloud IAM, Entra ID), shared with the
/// PostgreSQL driver.
#[path = "../../postgres/src/cloud_auth.rs"]
pub(crate) mod cloud_auth;
mod create_db;
mod dependents;
mod design;
mod eta;
mod functions;
mod health;
mod index_usage;
mod jobs;
mod lineage;
mod monitor;
mod objects_page;
mod permissions;
mod plan;
mod processes;
mod profiler;
mod properties;
mod read_only;
mod references;
mod rename;
mod rename_db;
mod scheduler;
mod security;
mod session;
mod settings;
mod sql_mode;
mod stats;
mod structure;
mod top_statements;
mod transfer;
mod vectors;

use dbine_driver::{
    async_trait, Capabilities, ConnectionConfig, CreateTemplate, DdlParts, DesignerSpec, Driver,
    DriverInfo, Error, Family, Field, Language, ObjectKindInfo, ObjectRef, Result, ScriptDefaults,
    ScriptDialect, ScriptError, ScriptMode, Session, TableSchema, TlsLevel, TlsSupport,
};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, SslOpts};
use session::MySqlSession;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    MySql,
    MariaDb,
    TiDb,
    OceanBase,
    SingleStore,
    StarRocks,
    Doris,
    Databend,
    Manticore,
    GreptimeDb,
    /// Amazon Aurora MySQL: MySQL with Aurora's storage and replica views.
    AuroraMySql,
    /// Cloud SQL for MySQL: managed MySQL on Google Cloud.
    CloudSqlMySql,
    /// VeloDB: managed Apache Doris.
    VeloDb,
}

impl Variant {
    /// Prepared statements with bound values behave as MySQL's
    /// (`Session::execute_bound`); the rest get the values as literals.
    pub(crate) fn binds(self) -> bool {
        matches!(
            self,
            Variant::MySql
                | Variant::MariaDb
                | Variant::AuroraMySql
                | Variant::CloudSqlMySql
                | Variant::TiDb
                | Variant::SingleStore
                | Variant::OceanBase
        )
    }

    const ALL: [Variant; 13] = [
        Variant::MySql,
        Variant::MariaDb,
        Variant::TiDb,
        Variant::OceanBase,
        Variant::SingleStore,
        Variant::StarRocks,
        Variant::Doris,
        Variant::Databend,
        Variant::Manticore,
        Variant::GreptimeDb,
        Variant::AuroraMySql,
        Variant::CloudSqlMySql,
        Variant::VeloDb,
    ];

    /// The engine a managed product behaves as; everything but the
    /// connection form and the monitor goes by it.
    pub(crate) fn base(self) -> Variant {
        match self {
            Variant::AuroraMySql | Variant::CloudSqlMySql => Variant::MySql,
            Variant::VeloDb => Variant::Doris,
            v => v,
        }
    }

    /// An interactive read stops at the display cap with
    /// `sql_select_limit` (see `session::CAP_SELECTS`): the MySQL and
    /// MariaDB servers, managed ones included. The other engines read their
    /// whole result, past the cap only counted.
    pub(crate) fn caps_selects(self) -> bool {
        matches!(self.base(), Variant::MySql | Variant::MariaDb)
    }

    /// Managed services that authenticate with short-lived IAM tokens sent
    /// as the password (mysql_clear_password, over TLS).
    fn iam_tokens(self) -> bool {
        matches!(self, Variant::AuroraMySql | Variant::CloudSqlMySql)
    }

    /// The cloud sign-ins the form offers: MySQL itself (RDS, Azure
    /// Database for MySQL, Cloud SQL by IP) gets the three; RDS for MariaDB
    /// takes AWS IAM; each managed product, its own cloud.
    fn cloud_offer(self) -> cloud_auth::Offer {
        match self {
            Variant::MySql => cloud_auth::Offer {
                aws: true,
                gcp: true,
                azure: true,
            },
            Variant::MariaDb | Variant::AuroraMySql => cloud_auth::Offer {
                aws: true,
                ..Default::default()
            },
            Variant::CloudSqlMySql => cloud_auth::Offer {
                gcp: true,
                ..Default::default()
            },
            _ => cloud_auth::Offer::default(),
        }
    }

    fn default_port(self) -> u16 {
        match self.base() {
            Variant::MySql | Variant::MariaDb | Variant::SingleStore => 3306,
            Variant::TiDb => 4000,
            Variant::OceanBase => 2881,
            Variant::StarRocks | Variant::Doris => 9030,
            Variant::Databend => 3307,
            Variant::Manticore => 9306,
            Variant::GreptimeDb => 4002,
            _ => unreachable!("managed variants map to their base"),
        }
    }

    /// Real MySQL servers; the rest only emulate parts of it.
    pub(crate) fn is_mysql_server(self) -> bool {
        matches!(self, Variant::MySql | Variant::MariaDb)
    }

    /// `KILL QUERY <connection id>` stops a statement.
    pub(crate) fn has_kill_query(self) -> bool {
        !matches!(
            self,
            Variant::Databend | Variant::Manticore | Variant::GreptimeDb
        )
    }

    /// Reports who waits on whose locks (`Session::blocking`) and ends
    /// sessions with KILL: InnoDB's lock waits, TiDB's DATA_LOCK_WAITS.
    pub(crate) fn has_lock_waits(self) -> bool {
        matches!(self, Variant::MySql | Variant::MariaDb | Variant::TiDb)
    }

    /// Stored procedures and functions in information_schema.ROUTINES.
    pub(crate) fn has_routines(self) -> bool {
        matches!(
            self,
            Variant::MySql | Variant::MariaDb | Variant::OceanBase | Variant::SingleStore
        )
    }

    /// Enforced foreign keys (TiDB since 6.6).
    pub(crate) fn has_foreign_keys(self) -> bool {
        matches!(
            self,
            Variant::MySql | Variant::MariaDb | Variant::TiDb | Variant::OceanBase
        )
    }

    pub(crate) fn has_triggers(self) -> bool {
        matches!(self, Variant::MySql | Variant::MariaDb | Variant::OceanBase)
    }

    /// `CREATE SEQUENCE` objects (MariaDB 10.3+, TiDB, OceanBase, Databend).
    pub(crate) fn has_sequences(self) -> bool {
        matches!(
            self,
            Variant::MariaDb | Variant::TiDb | Variant::OceanBase | Variant::Databend
        )
    }

    /// CHECK constraints (MySQL 8.0.16+, MariaDB, OceanBase, TiDB 7.2+).
    pub(crate) fn has_checks(self) -> bool {
        matches!(
            self,
            Variant::MySql | Variant::MariaDb | Variant::TiDb | Variant::OceanBase
        )
    }

    /// A single namespace: no databases to pick.
    pub(crate) fn single_namespace(self) -> bool {
        self == Variant::Manticore
    }

    /// `SET autocommit = 0` keeps a transaction open until COMMIT /
    /// ROLLBACK, and OK packets carry SERVER_STATUS_IN_TRANS.
    /// A notebook write's staging path: temporary tables, transactions
    /// and a bulk load.
    pub(crate) fn writes_staged(self) -> bool {
        matches!(
            self.base(),
            Variant::MySql | Variant::MariaDb | Variant::TiDb
        )
    }

    pub(crate) fn has_transactions(self) -> bool {
        matches!(
            self,
            Variant::MySql | Variant::MariaDb | Variant::TiDb | Variant::OceanBase
        )
    }

    /// MariaDB's TLS names (`ssl`, `ssl-verify-server-cert`) instead of
    /// MySQL's `ssl-mode`: MariaDB and OceanBase.
    fn mariadb_tls(self) -> bool {
        matches!(self, Variant::MariaDb | Variant::OceanBase)
    }

    /// The TLS options, as the engine's own client spells them: MySQL's
    /// `ssl-mode` and `ssl-ca`, or MariaDB's `ssl`, `ssl-verify-server-cert`
    /// and `ssl-ca`. New connections verify the certificate (Cloud SQL: the
    /// chain, against its `server-ca.pem`). A connection saved before them
    /// reads them from its `encrypt` / `trust_server_certificate` pair: ff and
    /// ft plaintext, tf verified, tt TLS without checks.
    fn tls_fields(self) -> Vec<Field> {
        if self.mariadb_tls() {
            return vec![
                Field::tls_switch(
                    SSL,
                    SSL,
                    TlsLevel::VerifyFull,
                    TlsLevel::Off,
                    true,
                    ["false", "false", "true", "true"],
                ),
                Field::tls_skip_verify(
                    SSL_VERIFY_SERVER_CERT,
                    SSL_VERIFY_SERVER_CERT,
                    true,
                    ["true", "true", "true", "false"],
                )
                .when(SSL, &["true"]),
                Field::tls_ca_file(CA_CERT, "ssl-ca")
                    .help("Opcional, con TLS: el certificado raíz que firma el del servidor.")
                    .when(SSL, &["true"]),
            ];
        }
        let verified = if self == Variant::CloudSqlMySql {
            "VERIFY_CA"
        } else {
            "VERIFY_IDENTITY"
        };
        vec![
            Field::tls_mode(
                SSL_MODE,
                SSL_MODE,
                &[
                    ("DISABLED", "DISABLED (sin TLS)", TlsLevel::Off),
                    (
                        "PREFERRED",
                        "PREFERRED (TLS si el servidor lo ofrece, sin verificar)",
                        TlsLevel::Optional,
                    ),
                    (
                        "REQUIRED",
                        "REQUIRED (TLS sin verificar el certificado)",
                        TlsLevel::Unverified,
                    ),
                    (
                        "VERIFY_CA",
                        "VERIFY_CA (verifica la CA de ssl-ca, no el nombre)",
                        TlsLevel::VerifyCa,
                    ),
                    (
                        "VERIFY_IDENTITY",
                        "VERIFY_IDENTITY (verifica la CA y el nombre)",
                        TlsLevel::VerifyFull,
                    ),
                ],
                verified,
                ["DISABLED", "DISABLED", "VERIFY_IDENTITY", "REQUIRED"],
            ),
            Field::tls_ca_file(CA_CERT, "ssl-ca").help(
                "La CA que firmó el certificado del servidor, en PEM: obligatoria con VERIFY_CA.",
            ),
        ]
    }

    fn info(product: Variant) -> DriverInfo {
        let (id, name, family) = match product {
            Variant::MySql => ("mysql", "MySQL", Family::Relational),
            Variant::MariaDb => ("mariadb", "MariaDB", Family::Relational),
            Variant::TiDb => ("tidb", "TiDB", Family::Relational),
            Variant::OceanBase => ("oceanbase", "OceanBase (MySQL)", Family::Relational),
            Variant::SingleStore => ("singlestore", "SingleStore", Family::Relational),
            Variant::StarRocks => ("starrocks", "StarRocks", Family::Analytical),
            Variant::Doris => ("doris", "Apache Doris", Family::Analytical),
            Variant::Databend => ("databend", "Databend", Family::Analytical),
            Variant::Manticore => ("manticore", "Manticore Search", Family::Search),
            Variant::GreptimeDb => ("greptimedb", "GreptimeDB", Family::TimeSeries),
            Variant::AuroraMySql => ("aurora-mysql", "Amazon Aurora MySQL", Family::Relational),
            Variant::CloudSqlMySql => {
                ("cloudsql-mysql", "Cloud SQL para MySQL", Family::Relational)
            }
            Variant::VeloDb => ("velodb", "VeloDB", Family::Analytical),
        };
        let v = product.base();
        let mut object_kinds = vec![ObjectKindInfo::tables()];
        if v != Variant::Manticore {
            object_kinds.push(ObjectKindInfo::views());
        }
        if v == Variant::StarRocks {
            object_kinds.push(ObjectKindInfo::materialized_views());
        }
        if v.has_routines() {
            object_kinds.push(ObjectKindInfo::procedures());
            object_kinds.push(ObjectKindInfo::functions());
        }
        if v.has_triggers() {
            object_kinds.push(ObjectKindInfo::triggers());
        }
        if v.has_sequences() {
            object_kinds.push(ObjectKindInfo::sequences());
        }
        let mut fields = vec![Field::host(), Field::port()];
        if !v.single_namespace() {
            fields.push(Field::database());
        }
        fields.extend([Field::username(), Field::password()]);
        fields.extend(product.tls_fields());
        fields.push(Field::read_only());
        managed_fields(product, &mut fields);
        cloud_auth::adapt(&mut fields, product.cloud_offer());
        DriverInfo {
            tls: TlsSupport::Configurable,
            tls_port: None,
            id,
            name,
            family,
            language: Language::Sql,
            dialect: "mysql",
            default_port: v.default_port(),
            fields,
            databases_label: if v.single_namespace() {
                ""
            } else {
                "Bases de datos"
            },
            has_schemas: false,
            object_kinds,
        }
    }
}

pub fn drivers() -> Vec<Arc<dyn Driver>> {
    Variant::ALL
        .iter()
        .map(|&p| {
            Arc::new(MySqlDriver {
                variant: p.base(),
                product: p,
                info: Variant::info(p),
            }) as Arc<dyn Driver>
        })
        .collect()
}

/// Managed services: TLS on by default, a CA bundle and IAM-token help.
fn managed_fields(product: Variant, fields: &mut [Field]) {
    let (encrypt_help, password_help) = match product {
        Variant::AuroraMySql => (
            "Aurora acepta TLS; para verificar el certificado, indicá el paquete de CA de Amazon RDS (global-bundle.pem).",
            "Contraseña o un token IAM pegado. Para no pegar tokens que vencen, elegí Autenticación → AWS IAM.",
        ),
        Variant::CloudSqlMySql => (
            "Cloud SQL puede exigir TLS; indicá el server-ca.pem de la instancia para verificarlo. Los certificados de cliente no están soportados: usá el Cloud SQL Auth Proxy si la instancia los exige.",
            "Contraseña o un token de IAM pegado. Para no pegar tokens que vencen, elegí Autenticación → Google Cloud IAM.",
        ),
        Variant::VeloDb => ("VeloDB Cloud exige TLS en los endpoints públicos.", ""),
        _ => return,
    };
    for f in fields.iter_mut() {
        match f.key {
            SSL_MODE => f.help = encrypt_help,
            "password" if !password_help.is_empty() => f.help = password_help,
            _ => {}
        }
    }
}

pub struct MySqlDriver {
    /// The engine it behaves as.
    variant: Variant,
    /// What the user picked (differs for managed services).
    product: Variant,
    info: DriverInfo,
}

impl MySqlDriver {
    /// The update script, with the columns that hold bytes (`binary`, by
    /// name) written as `X'…'` (see [`design::update_script_binary`]).
    fn update_with(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        binary: &dyn Fn(&str) -> bool,
    ) -> Result<String> {
        if !vectors::supported(self.product) {
            let text = |l: &[(String, serde_json::Value)]| -> Vec<(String, serde_json::Value)> {
                l.iter()
                    .map(|(k, v)| (k.clone(), vectors::array_as_text(v)))
                    .collect()
            };
            let changes: Vec<dbine_driver::RowChange> = changes
                .iter()
                .map(|c| dbine_driver::RowChange {
                    key: text(&c.key),
                    set: text(&c.set),
                    row: text(&c.row),
                    ..Default::default()
                })
                .collect();
            return design::update_script_binary(self.variant, target, &changes, binary);
        }
        design::update_script_binary(self.variant, target, changes, binary)
    }
}

#[async_trait]
impl Driver for MySqlDriver {
    /// Other databases as `db.table` / `db.schema.table` in one query.
    fn cross_database(&self) -> bool {
        matches!(
            self.info.id,
            "mysql"
                | "mariadb"
                | "aurora-mysql"
                | "cloudsql-mysql"
                | "tidb"
                | "oceanbase"
                | "singlestore"
                | "doris"
                | "starrocks"
                | "databend"
                | "velodb"
                | "greptimedb"
        )
    }

    fn info(&self) -> &DriverInfo {
        &self.info
    }

    /// The server sends no more than the cap + 1 rows of an interactive
    /// read (`sql_select_limit`, see `session::CAP_SELECTS`).
    fn stops_at_cap(&self) -> bool {
        self.variant.caps_selects()
    }

    /// Manticore has no SQL EXPLAIN; the others at least a plain one.
    fn supports_explain(&self) -> bool {
        self.variant != Variant::Manticore
    }

    fn capabilities(&self) -> Capabilities {
        let mut c = design::capabilities(self.variant);
        // Aurora MySQL and Cloud SQL behave as MySQL, but not its VECTOR.
        c.vectors = vectors::supported(self.product);
        c
    }

    /// "Nueva base de datos"'s options (see [`create_db`]).
    fn create_database_fields(&self) -> Vec<dbine_driver::Field> {
        create_db::fields(self.variant)
    }

    fn create_database_script(
        &self,
        name: &str,
        options: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        create_db::script(self.variant, name, options)
    }

    fn alter_database_script(
        &self,
        database: &str,
        changes: &std::collections::BTreeMap<String, String>,
    ) -> Result<String> {
        properties::script(self.variant, database, changes)
    }

    /// `LOAD DATA LOCAL INFILE` or big multi-row INSERTs (see `transfer`);
    /// Manticore, INSERTs that write its vectors: every variant.
    fn supports_bulk_load(&self) -> bool {
        true
    }

    /// Notebook writes stage into a `TEMPORARY` table and apply in one
    /// transaction: the engines with both (and a bulk load).
    fn write_modes(&self) -> Vec<dbine_driver::WriteMode> {
        if self.variant.writes_staged() {
            dbine_driver::WriteMode::WITH_INSERT_NEW.to_vec()
        } else {
            Vec::new()
        }
    }

    /// GreptimeDB has no UPDATE: a row is replaced by inserting it again.
    fn append_only(&self) -> dbine_driver::AppendOnly {
        if self.variant == Variant::GreptimeDb {
            dbine_driver::AppendOnly::All
        } else {
            dbine_driver::AppendOnly::No
        }
    }

    fn supports_profiler(&self) -> bool {
        true
    }

    /// A BLOB or binary string the grid cut at 1 KiB, read whole by its
    /// row's key (`Session::cell_value`).
    fn supports_cell_value(&self) -> bool {
        true
    }

    /// A whole `0x…` goes into a column that holds bytes as `X'…'` (see
    /// [`design::key_literal`]); GreptimeDB has no UPDATE and Manticore no
    /// binary type.
    fn writes_binary_hex(&self) -> bool {
        !matches!(self.variant, Variant::GreptimeDb | Variant::Manticore)
    }

    /// Every variant with indexes to list (see `index_usage`); the ones
    /// without counters list them with a note.
    fn supports_index_usage(&self) -> bool {
        index_usage::supported(self.variant)
    }

    /// Invisible (MySQL 8.0+, Aurora, Cloud SQL, TiDB, OceanBase) or
    /// ignored (MariaDB 10.6+) indexes; see `index_usage::toggle_script`.
    fn supports_index_toggle(&self) -> bool {
        index_usage::toggle_supported(self.variant)
    }

    fn index_toggle_script(
        &self,
        table: &ObjectRef,
        index: &dbine_driver::IndexUsage,
        enable: bool,
    ) -> Result<dbine_driver::SyncScript> {
        index_usage::toggle_script(self.variant, table, index, enable)
    }

    /// Tables and views with `RENAME TABLE`, columns with `CHANGE COLUMN`,
    /// indexes with `RENAME INDEX`; the emulations, tables only (see `rename`).
    fn rename_spec(&self) -> Option<dbine_driver::RenameSpec> {
        rename::spec(self.variant)
    }

    fn rename_script(&self, req: &dbine_driver::RenameRequest) -> Result<dbine_driver::SyncScript> {
        rename::script(self.variant, req)
    }

    /// MySQL and MariaDB: a new database, the tables moved with
    /// `RENAME TABLE` and the code created again (see `rename_db`).
    fn rename_database_script(
        &self,
        database: &str,
        new_name: &str,
        objects: &[dbine_driver::rename::DatabaseObject],
    ) -> Result<dbine_driver::SyncScript> {
        rename_db::script(self.variant, database, new_name, objects)
    }

    /// MySQL, MariaDB and TiDB: measured plans and `ANALYZE TABLE` (see
    /// `plan::refreshes_statistics`).
    fn supports_refresh_statistics(&self) -> bool {
        plan::refreshes_statistics(self.variant)
    }

    fn refresh_statistics_script(&self, objects: &[String]) -> Result<dbine_driver::SyncScript> {
        plan::refresh_statistics_script(self.variant, objects)
    }

    /// "Comparar configuración" on every variant (see `settings`).
    fn supports_settings_script(&self) -> bool {
        settings::supported(self.variant)
    }

    fn settings_script(
        &self,
        changes: &dbine_driver::SettingsChanges,
    ) -> Result<dbine_driver::SyncScript> {
        settings::script(self.product, changes).map(dbine_driver::settings::terminated)
    }

    fn script_dialect(&self) -> ScriptDialect {
        script_dialect(self.variant)
    }

    /// Its sql_mode's readings: with and without backslash escapes
    /// (`NO_BACKSLASH_ESCAPES`), "…" as strings or names (`ANSI_QUOTES`).
    fn script_dialects(&self) -> Vec<ScriptDialect> {
        [(false, false), (true, false), (false, true), (true, true)]
            .into_iter()
            .map(|(nbe, ansi)| script_dialect_with(self.variant, nbe, ansi))
            .collect()
    }

    /// One statement per request on the tab's connection, as the mysql CLI
    /// sends them: USE, SET, @vars and temporary tables carry over.
    fn script_mode(&self) -> ScriptMode {
        ScriptMode::PerStatement
    }

    /// The mysql CLI stops at the first error (`--force` goes on).
    fn script_defaults(&self) -> ScriptDefaults {
        ScriptDefaults {
            continue_on_error: false,
            ..ScriptDefaults::for_language(Language::Sql)
        }
    }

    fn supports_manual_transactions(&self) -> bool {
        self.variant.has_transactions()
    }

    fn security(&self) -> Option<dbine_driver::SecuritySpec> {
        security::supported(self.variant).then(|| security::spec_for(self.variant))
    }

    fn security_script(&self, action: &dbine_driver::SecurityAction) -> Result<String> {
        if !security::supported(self.variant) {
            return Err(Error::Unsupported(
                "este motor no administra usuarios desde DBine".into(),
            ));
        }
        security::script_for(self.variant, action)
    }

    fn backup(&self) -> Option<dbine_driver::BackupSpec> {
        backup::spec(self.product)
    }

    fn backup_script(&self, action: &dbine_driver::BackupAction) -> Result<String> {
        backup::script(self.product, action)
    }

    fn designer(&self) -> Option<DesignerSpec> {
        let mut d = design::designer(self.variant);
        if !vectors::supported(self.product) {
            let own = vectors::data_types(self.variant);
            d.data_types.retain(|t| !own.contains(t));
            d.vector_indexes = None;
        }
        Some(d)
    }

    fn vector_search_spec(&self) -> Option<dbine_driver::VectorSearchSpec> {
        vectors::search_spec(self.product)
    }

    fn vector_search(
        &self,
        target: &ObjectRef,
        req: &dbine_driver::VectorSearch,
    ) -> Result<dbine_driver::VectorSearchScript> {
        vectors::search(self.product, target, req, &|q| {
            self.filtered_browse(q, &req.filters)
        })
    }

    fn create_templates(&self) -> Vec<CreateTemplate> {
        let kinds: Vec<&'static str> = self.info.object_kinds.iter().map(|k| k.id).collect();
        design::templates(self.variant, &kinds)
    }

    fn table_ddl(&self, table: &TableSchema, parts: DdlParts) -> Result<String> {
        design::table_ddl(self.variant, table, parts)
    }

    fn supports_schema_sync(&self) -> bool {
        true
    }

    fn sync_script(
        &self,
        changes: &[dbine_driver::TableChange],
    ) -> Result<dbine_driver::SyncScript> {
        design::sync_script(self.variant, changes)
    }

    fn insert_script(
        &self,
        target: &ObjectRef,
        columns: &[String],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        if !vectors::supported(self.product) {
            let rows: Vec<Vec<serde_json::Value>> = rows
                .iter()
                .map(|r| r.iter().map(vectors::array_as_text).collect())
                .collect();
            return Ok(design::insert_script(self.variant, target, columns, &rows));
        }
        Ok(design::insert_script(self.variant, target, columns, rows))
    }

    fn update_script(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
    ) -> Result<String> {
        self.update_with(target, changes, &|_| false)
    }

    fn delete_script(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
    ) -> Result<String> {
        if !vectors::supported(self.product) {
            let keys: Vec<Vec<(String, serde_json::Value)>> = keys
                .iter()
                .map(|k| {
                    k.iter()
                        .map(|(c, v)| (c.clone(), vectors::array_as_text(v)))
                        .collect()
                })
                .collect();
            return design::delete_script(self.variant, target, &keys);
        }
        design::delete_script(self.variant, target, keys)
    }

    /// With the target's types: an array for a JSON or text column is its
    /// JSON text (not a vector literal), a vector column's text value is
    /// written as the engine's vector literal, and a list column keeps its
    /// array literal. The rest as [`Driver::insert_script`].
    fn insert_script_typed(
        &self,
        target: &ObjectRef,
        columns: &[dbine_driver::ResultColumn],
        rows: &[Vec<serde_json::Value>],
    ) -> Result<String> {
        let names: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
        let slots = vectors::slots(self.product, columns);
        let rows: Vec<Vec<serde_json::Value>> = rows
            .iter()
            .map(|r| {
                r.iter()
                    .enumerate()
                    .map(|(i, x)| {
                        vectors::typed_value(
                            slots.get(i).copied().unwrap_or(vectors::Slot::Unknown),
                            x,
                        )
                    })
                    .collect()
            })
            .collect();
        // Bytes as hex literals, by the column's type.
        let binary: Vec<bool> = columns
            .iter()
            .map(|c| c.vector.is_none() && design::is_binary_type(&c.type_name))
            .collect();
        let rows: Vec<Vec<serde_json::Value>> = if vectors::supported(self.product) {
            rows
        } else {
            rows.iter()
                .map(|r| r.iter().map(vectors::array_as_text).collect())
                .collect()
        };
        Ok(design::insert_script_binary(
            self.variant,
            target,
            &names,
            &rows,
            &binary,
        ))
    }

    fn update_script_typed(
        &self,
        target: &ObjectRef,
        changes: &[dbine_driver::RowChange],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        let slot_of = vectors::slots_by_name(self.product, types);
        let changes: Vec<dbine_driver::RowChange> = changes
            .iter()
            .map(|c| dbine_driver::RowChange {
                key: vectors::typed_pairs(&c.key, &slot_of),
                set: vectors::typed_pairs(&c.set, &slot_of),
                row: vectors::typed_pairs(&c.row, &slot_of),
                ..Default::default()
            })
            .collect();
        self.update_with(target, &changes, &|c| design::binary_column(types, c))
    }

    fn delete_script_typed(
        &self,
        target: &ObjectRef,
        keys: &[Vec<(String, serde_json::Value)>],
        types: &[dbine_driver::ResultColumn],
    ) -> Result<String> {
        let slot_of = vectors::slots_by_name(self.product, types);
        let keys: Vec<Vec<(String, serde_json::Value)>> = keys
            .iter()
            .map(|k| vectors::typed_pairs(k, &slot_of))
            .collect();
        self.delete_script(target, &keys)
    }

    fn filtered_browse(
        &self,
        browse: &str,
        filters: &[dbine_driver::ColumnFilter],
    ) -> Result<String> {
        design::filtered_browse(self.variant, browse, filters)
    }

    async fn connect(
        &self,
        cfg: &ConnectionConfig,
        database: Option<&str>,
    ) -> Result<Box<dyn Session>> {
        let v = self.variant;
        let db = database
            .or(Some(cfg.database.as_str()))
            .filter(|d| !d.is_empty() && !v.single_namespace())
            .map(str::to_string);
        let mut builder = OptsBuilder::default()
            .ip_or_hostname(if cfg.host.is_empty() {
                "localhost"
            } else {
                cfg.host.as_str()
            })
            .tcp_port(cfg.port_or(v.default_port()))
            .user(cfg.username.as_deref().filter(|u| !u.is_empty()))
            .db_name(db.clone())
            .prefer_socket(false);
        if !v.is_mysql_server() {
            // Skip mysql_async's `SELECT @@max_allowed_packet, @@wait_timeout`,
            // which not every emulation answers.
            builder = builder
                .max_allowed_packet(Some(64 * 1024 * 1024))
                .wait_timeout(Some(28_800));
        }
        // A cloud sign-in: a new token before every connect (the app opens
        // every session through here; the session signs again for its own
        // reconnects).
        let spec = cloud_auth::Spec {
            default_port: v.default_port(),
            gcp_access_token: false,
            mysql: true,
        };
        // Before any token is asked for: a cloud sign-in needs a verified
        // server.
        let level = tls_level(self.product, cfg)?;
        let cloud = cloud_auth::login(cfg, spec).await?;
        match &cloud {
            Some(login) => {
                builder = builder.pass(Some(login.password.clone()));
                if let (Some(u), true) = (
                    &login.user,
                    cfg.username.as_deref().is_none_or(|u| u.is_empty()),
                ) {
                    builder = builder.user(Some(u.clone()));
                }
            }
            None => builder = builder.pass(cfg.password.as_deref()),
        }
        // PREFERRED: TLS when the server offers it, else plaintext.
        let plain = (level == TlsLevel::Optional).then(|| builder.clone());
        if level != TlsLevel::Off {
            builder = builder.ssl_opts(ssl_opts(self.product, cfg, level)?);
            // IAM and Entra ID tokens go as mysql_clear_password, only over
            // TLS whose peer was verified.
            if (self.product.iam_tokens() || cloud.is_some()) && level.verified() {
                builder = builder.enable_cleartext_plugin(true);
            }
        }
        let mut opts = Opts::from(builder);
        let names = self.product.mariadb_tls();
        let mut conn = match open(opts.clone()).await? {
            Ok(conn) => conn,
            // The server doesn't offer TLS: it said so in its greeting,
            // before any credential went out.
            Err(mysql_async::Error::Driver(
                mysql_async::DriverError::NoClientSslFlagFromServer,
            )) if plain.is_some() => {
                opts = Opts::from(plain.expect("checked"));
                open(opts.clone())
                    .await?
                    .map_err(|e| connect_error(e, names))?
            }
            Err(e) => return Err(connect_error(e, names)),
        };

        // Best effort: an engine that refuses these still works, and the
        // ReadOnlySession wrapper guards read-only connections anyway.
        let mut setup = vec!["SET NAMES utf8mb4"];
        if cfg.read_only {
            setup.push("SET SESSION TRANSACTION READ ONLY");
        }
        for s in setup {
            if let Err(e) = conn.query_drop(s).await {
                tracing::debug!("{}: {s}: {e}", self.info.id);
            }
        }
        let mut session = MySqlSession::new(conn, opts, self.product, db);
        session.setup = cfg.option(session::SESSION_SETUP) == Some("true");
        // Before any statement of the user's: read later, it would reset
        // their FOUND_ROWS(), ROW_COUNT() and warnings.
        session.read_string_modes().await;
        if let Some(login) = cloud {
            session.identity = login.identity;
            let mut again = cfg.clone();
            again.options.remove(cloud_auth::DESCRIBE);
            session.relogin = Some(Arc::new((again, spec)));
        }
        Ok(Box::new(session))
    }
}

/// A connect, in time or not.
async fn open(opts: Opts) -> Result<std::result::Result<Conn, mysql_async::Error>> {
    tokio::time::timeout(Duration::from_secs(20), Conn::new(opts))
        .await
        .map_err(|_| {
            Error::connect_failed(dbine_driver::ConnectFailure::new(
                dbine_driver::ConnectFailureKind::Timeout,
                "tiempo de espera agotado",
            ))
        })
}

/// MySQL's `ssl-mode`.
pub(crate) const SSL_MODE: &str = "ssl-mode";
/// MariaDB's `ssl` switch.
pub(crate) const SSL: &str = "ssl";
/// MariaDB's `ssl-verify-server-cert`.
pub(crate) const SSL_VERIFY_SERVER_CERT: &str = "ssl-verify-server-cert";
/// `ssl-ca`, stored under the key it always had.
pub(crate) const CA_CERT: &str = "ca_cert";

/// The connection's TLS level by its options (see [`Variant::tls_fields`]).
/// A cloud sign-in needs a verified one; a connection saved before the
/// options with a cloud sign-in always went verified (and refused "trust
/// the server certificate").
fn tls_level(product: Variant, cfg: &ConnectionConfig) -> Result<TlsLevel> {
    let fields = product.tls_fields();
    let mode = &fields[0];
    let cloud = cloud_auth::method(cfg).is_some();
    let hint = if product.mariadb_tls() {
        "ssl + ssl-verify-server-cert"
    } else {
        "ssl-mode=VERIFY_CA / VERIFY_IDENTITY"
    };
    if cloud && cfg.option(mode.key).is_none() {
        return if cfg.trust_server_certificate {
            Err(cloud_auth::unverified_tls(hint))
        } else {
            Ok(TlsLevel::VerifyFull)
        };
    }
    let value = cfg.tls_value(mode).unwrap_or("").trim();
    let level = if product.mariadb_tls() {
        let on = matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "1" | "on" | "yes"
        );
        let skip = cfg
            .tls_value(&fields[1])
            .is_some_and(|v| fields[1].tls_skips(v.trim()));
        match (on, skip) {
            (false, _) => TlsLevel::Off,
            (true, false) => TlsLevel::VerifyFull,
            (true, true) => TlsLevel::Unverified,
        }
    } else {
        let value = value.to_ascii_uppercase().replace('-', "_");
        mode.tls_level_of(&value).ok_or_else(|| {
            Error::Connect(format!(
                "ssl-mode: «{value}» no es un valor de MySQL (DISABLED, PREFERRED, REQUIRED, VERIFY_CA, VERIFY_IDENTITY)"
            ))
        })?
    };
    if cloud && !level.verified() {
        return Err(cloud_auth::unverified_tls(hint));
    }
    Ok(level)
}

/// TLS for a level above `Off`. Without checks (`PREFERRED`, `REQUIRED`)
/// any certificate is accepted. `VERIFY_CA` checks the chain against
/// `ssl-ca` only (the system roots off, as the MySQL client does), which it
/// needs. `VERIFY_IDENTITY` checks chain and name, with `ssl-ca` on top of
/// the system's roots, except Cloud SQL (or Google Cloud IAM) with its CA:
/// its certificate names the instance, not the IP dialed, so only the chain
/// is checked and only that CA anchors it (otherwise any publicly trusted
/// certificate would get the password or the token). Aurora and AWS IAM
/// trust Amazon's RDS CAs when `ssl-ca` is empty. Through an SSH tunnel the
/// client dials 127.0.0.1: the name checked is the real server's.
fn ssl_opts(product: Variant, cfg: &ConnectionConfig, level: TlsLevel) -> Result<SslOpts> {
    let ca = cfg.option(CA_CERT).map(str::trim).filter(|p| !p.is_empty());
    let rds = cloud_auth::method(cfg) == Some(cloud_auth::AWS) || product == Variant::AuroraMySql;
    let mut ssl = SslOpts::default();
    if let Some(ca) = ca {
        ssl = ssl.with_root_certs(vec![std::path::PathBuf::from(ca).into()]);
    } else if rds {
        // Amazon's RDS CAs are in no system store.
        ssl = ssl.with_root_certs(vec![cloud_auth::RDS_CA_BUNDLE.into()]);
    }
    let real = cfg.tls_server_name();
    let tunnelled = real != cfg.host.trim();
    let cloud_sql = ca.is_some()
        && (product == Variant::CloudSqlMySql || cloud_auth::method(cfg) == Some(cloud_auth::GCP));
    Ok(match level {
        TlsLevel::Off | TlsLevel::Optional | TlsLevel::Unverified => ssl
            .with_danger_accept_invalid_certs(true)
            .with_danger_skip_domain_validation(true),
        TlsLevel::VerifyCa => {
            if ca.is_none() && !rds {
                return Err(Error::Connect(
                    "ssl-mode=VERIFY_CA necesita la CA del servidor en ssl-ca".into(),
                ));
            }
            ssl.with_danger_skip_domain_validation(true)
                .with_disable_built_in_roots(true)
        }
        TlsLevel::VerifyFull if cloud_sql => ssl
            .with_danger_skip_domain_validation(true)
            .with_disable_built_in_roots(true),
        TlsLevel::VerifyFull if tunnelled => {
            ssl.with_danger_tls_hostname_override(Some(real.to_string()))
        }
        TlsLevel::VerifyFull => ssl,
    })
}

/// A failed connect, classified; a TLS failure says which option to change,
/// in the engine's own names (`names`: MariaDB's).
fn connect_error(e: mysql_async::Error, names: bool) -> Error {
    let mut f = match e {
        // ER_ACCESS_DENIED_ERROR, ER_DBACCESS_DENIED_ERROR
        mysql_async::Error::Server(s) if s.code == 1045 || s.code == 1044 => {
            return Error::AuthFailed(s.message)
        }
        // Classified for the app's explanation (same messages as before).
        mysql_async::Error::Server(s) => {
            dbine_driver::ConnectFailure::from_message(s.message).with_code(s.code)
        }
        mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer) => {
            dbine_driver::ConnectFailure::new(
                dbine_driver::ConnectFailureKind::TlsNotOffered,
                e.to_string(),
            )
        }
        other => dbine_driver::ConnectFailure::from_error(&other),
    };
    // The platform's TLS (Security.framework, SChannel) words a certificate
    // it can't verify in ways the shared classification doesn't know ("The
    // certificate was not trusted.").
    if f.kind == dbine_driver::ConnectFailureKind::Tls
        && f.message.to_ascii_lowercase().contains("certificate")
    {
        f.kind = dbine_driver::ConnectFailureKind::TlsUntrusted;
    }
    let hint = match (f.kind, names) {
        (dbine_driver::ConnectFailureKind::TlsNotOffered, false) => {
            "El servidor no ofrece TLS: elegí ssl-mode=PREFERRED o DISABLED para conectar sin cifrar."
        }
        (dbine_driver::ConnectFailureKind::TlsNotOffered, true) => {
            "El servidor no ofrece TLS: desmarcá ssl para conectar sin cifrar."
        }
        (dbine_driver::ConnectFailureKind::TlsUntrusted, false) => {
            "No se pudo verificar el certificado del servidor: indicá su CA en ssl-ca, o elegí ssl-mode=REQUIRED \
             si confiás en la red."
        }
        (dbine_driver::ConnectFailureKind::TlsUntrusted, true) => {
            "No se pudo verificar el certificado del servidor: indicá su CA en ssl-ca, o desmarcá \
             ssl-verify-server-cert si confiás en la red."
        }
        _ => "",
    };
    if !hint.is_empty() {
        f.message = format!("{}. {hint}", f.message);
    }
    Error::connect_failed(f)
}

/// A statement's failure: the server's message; an interrupted statement
/// (KILL QUERY) reads as a cancellation.
pub(crate) fn err(e: mysql_async::Error) -> Error {
    match e {
        // ER_QUERY_INTERRUPTED
        mysql_async::Error::Server(s) if s.code == 1317 => Error::Cancelled,
        mysql_async::Error::Server(s) => Error::Query(s.message),
        mysql_async::Error::Io(e) => Error::Connect(e.to_string()),
        other => Error::Query(other.to_string()),
    }
}

/// How the mysql CLI reads a script: `DELIMITER`, backslash escapes, `#`
/// and `-- ` comments. Manticore has no routines (no DELIMITER, no bodies).
pub(crate) fn script_dialect(v: Variant) -> ScriptDialect {
    let d = ScriptDialect::mysql();
    if v == Variant::Manticore {
        ScriptDialect {
            delimiter_command: false,
            compound_blocks: false,
            ..d
        }
    } else {
        d
    }
}

/// [`script_dialect`] as a session's `sql_mode` makes the server read it:
/// no backslash escapes with `NO_BACKSLASH_ESCAPES`, "…" names with
/// `ANSI_QUOTES`.
pub(crate) fn script_dialect_with(
    v: Variant,
    no_backslash: bool,
    ansi_quotes: bool,
) -> ScriptDialect {
    ScriptDialect {
        backslash_escapes: !no_backslash,
        dquote_idents: ansi_quotes,
        ..script_dialect(v)
    }
}

/// What "Verificar sintaxis" prepares: queries and DML (DDL is never
/// sent).
pub(crate) const CHECKED: &[&str] = &["select", "with", "insert", "update", "delete", "replace"];

/// A syntax error: ER_PARSE_ERROR (1064) or ER_SYNTAX_ERROR (1149).
pub(crate) fn is_syntax(e: &ScriptError) -> bool {
    matches!(e.code.as_deref(), Some("1064" | "1149"))
}

/// A statement's failure with the server's error number, SQLSTATE and,
/// for syntax errors, where in `sql` (the text that was sent) it is.
pub(crate) fn stmt_err(sql: &str, e: mysql_async::Error) -> Error {
    match e {
        mysql_async::Error::Server(s) if s.code != 1317 => {
            let mut e = ScriptError::new(s.message.clone()).with_code(s.code.to_string());
            if !s.state.is_empty() && s.state != "HY000" {
                e = e.with_sqlstate(s.state.clone());
            }
            let (offset, line) = error_position(sql, &s.message);
            if let Some(o) = offset {
                e = e.at_offset(o);
            }
            if let Some(l) = line {
                e = e.at_line(l);
            }
            // ER_SERVER_SHUTDOWN, MariaDB's ER_CONNECTION_KILLED, MySQL's
            // ER_CLIENT_INTERACTION_TIMEOUT: the connection is gone.
            if matches!(s.code, 1053 | 1927 | 4031) {
                e = e.fatal();
            }
            e.into()
        }
        other => err(other),
    }
}

/// Where a syntax error is, from the server's message: MySQL / MariaDB say
/// `… near 'rest of the text' at line N`, TiDB `… line N column C near "…"`.
/// The offset is that of the quoted text in `sql` (the end of the text
/// when the server quotes nothing: the statement ended too soon).
pub(crate) fn error_position(sql: &str, message: &str) -> (Option<usize>, Option<u32>) {
    let digits = |s: &str| -> Option<u32> {
        let n: String = s.chars().take_while(char::is_ascii_digit).collect();
        n.parse().ok().filter(|&n| n > 0)
    };
    let (near, line, column) = if let Some(i) = message.rfind("' at line ") {
        let Some(start) = message[..i].find("near '") else {
            return (None, None);
        };
        (
            &message[start + "near '".len()..i],
            digits(&message[i + "' at line ".len()..]),
            None,
        )
    } else if let Some(i) = message
        .find("line ")
        .filter(|_| message.contains(" column "))
    {
        // TiDB: `line 1 column 13 near "t" `.
        let rest = &message[i + "line ".len()..];
        let line = digits(rest);
        let column = rest
            .find(" column ")
            .and_then(|c| digits(&rest[c + " column ".len()..]));
        let near = rest
            .find("near \"")
            .map(|n| &rest[n + "near \"".len()..])
            .map(|r| r.rfind('"').map_or(r, |q| &r[..q]))
            .unwrap_or("");
        (near, line, column)
    } else {
        return (None, None);
    };
    let Some(line) = line else {
        return (None, None);
    };
    let line_start = if line == 1 {
        0
    } else {
        match sql.match_indices('\n').nth(line as usize - 2) {
            Some((i, _)) => i + 1,
            None => return (None, Some(line)),
        }
    };
    let offset = if near.is_empty() {
        Some(sql.trim_end().len().max(line_start))
    } else if near.chars().count() < 80
        && sql.trim_end().ends_with(near)
        && sql.trim_end().len() - near.len() >= line_start
    {
        // The server quotes the rest of the statement, up to 80 characters: an uncut
        // tail sits at the end, even when the same text shows up earlier on the line.
        Some(sql.trim_end().len() - near.len())
    } else {
        // The server cuts the quoted text (at 80 characters): look for its start.
        let probe: String = near.chars().take(40).collect();
        sql[line_start..]
            .find(probe.as_str())
            .map(|i| line_start + i)
            .or_else(|| {
                // TiDB's column is where the parser stopped, past the token.
                column
                    .map(|c| (line_start + c as usize).min(sql.len()))
                    .filter(|&o| sql.is_char_boundary(o))
            })
    };
    (offset, Some(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With `NO_BACKSLASH_ESCAPES` a `\` is a character: `'a\'` ends there
    /// and what follows runs (`INTO OUTFILE` writes a file); with
    /// `ANSI_QUOTES` "…" is a name, where `\` never escapes. The session's
    /// reading sees it; the default one doesn't.
    #[test]
    fn the_sql_mode_changes_the_reading() {
        use dbine_driver::read_only::first_write_for;
        let outfile = r"SELECT 'a\' --1 INTO OUTFILE '/var/lib/mysql-files/x'";
        let plain = script_dialect(Variant::MySql);
        assert_eq!(first_write_for(outfile, &plain), None);
        let no_bs = script_dialect_with(Variant::MySql, true, false);
        assert!(first_write_for(outfile, &no_bs).is_some());
        let ansi = r#"SELECT "a\"; DELETE FROM t; -- ""#;
        assert_eq!(first_write_for(ansi, &plain), None);
        let quotes = script_dialect_with(Variant::MySql, false, true);
        assert_eq!(first_write_for(ansi, &quotes).as_deref(), Some("DELETE"));
        assert_eq!(script_dialect_with(Variant::MySql, false, false), plain);
    }
    use dbine_driver::kinds;

    /// The scripts take a result's types as the wire names them
    /// ([`cells::result_column`]): a LONGTEXT (a BLOB on the wire) takes a
    /// typed `0x41` as text, and a BLOB, a BINARY(16) and a VARBINARY (a
    /// STRING and a VAR_STRING on the wire) take bytes, in the `SET`, in the
    /// `WHERE` and in an INSERT. Review of #310: a LONGTEXT got `X'41'`.
    #[test]
    fn wire_types_write_bytes_only_into_binary_columns() {
        use dbine_driver::RowChange;
        use mysql_async::consts::ColumnType::*;
        use serde_json::json;
        let col = |name: &str, t, charset| {
            cells::result_column(
                &mysql_async::Column::new(t)
                    .with_name(name.as_bytes())
                    .with_character_set(charset),
            )
        };
        // 255: utf8mb4_0900_ai_ci; 63: binary.
        let types = [
            col("id", MYSQL_TYPE_LONG, 63),
            col("lt", MYSQL_TYPE_BLOB, 255),
            col("bl", MYSQL_TYPE_BLOB, 63),
            col("b16", MYSQL_TYPE_STRING, 63),
            col("vb", MYSQL_TYPE_VAR_STRING, 63),
            col("vc", MYSQL_TYPE_VAR_STRING, 255),
        ];
        let t = ObjectRef {
            kind: "table".into(),
            schema: Some("d".into()),
            name: "t".into(),
        };
        let key = "0x00112233445566778899AABBCCDDEEFF";
        let change = RowChange {
            key: vec![("b16".into(), json!(key))],
            set: vec![
                ("lt".into(), json!("0x41")),
                ("bl".into(), json!("0x00FF")),
                ("vb".into(), json!("0x89504E47")),
                ("vc".into(), json!("0x42")),
            ],
            row: Vec::new(),
            ..Default::default()
        };
        for id in ["mysql", "mariadb"] {
            let d = drivers().into_iter().find(|d| d.info().id == id).unwrap();
            let up = d
                .update_script_typed(&t, std::slice::from_ref(&change), &types)
                .unwrap();
            assert_eq!(
                up,
                "UPDATE `d`.`t` SET `lt` = '0x41', `bl` = X'00FF', `vb` = X'89504E47', `vc` = '0x42' \
                 WHERE `b16` = X'00112233445566778899AABBCCDDEEFF';",
                "{id}"
            );
            let ins = d
                .insert_script_typed(
                    &t,
                    &types,
                    &[vec![
                        json!(1),
                        json!("0x41"),
                        json!("0x00FF"),
                        json!(key),
                        json!("0x89504E47"),
                        json!("0x42"),
                    ]],
                )
                .unwrap();
            assert!(
                ins.contains(&format!(
                    "(1, '0x41', X'00FF', X'{}', X'89504E47', '0x42')",
                    &key[2..]
                )),
                "{id}: {ins}"
            );
        }
    }

    #[test]
    fn syntax_is_1064_or_1149() {
        assert!(
            is_syntax(&ScriptError::new("x").with_code("1064"))
                && is_syntax(&ScriptError::new("x").with_code("1149"))
        );
        assert!(!is_syntax(&ScriptError::new("x").with_code("1146")));
        // Queries and DML only: DDL is never prepared for the check.
        assert!(CHECKED.contains(&"replace") && !CHECKED.contains(&"create"));
    }

    /// Nothing listens on the port: a classified, refused connect.
    #[tokio::test]
    async fn refused_connects_are_classified() {
        let d = drivers()
            .into_iter()
            .find(|d| d.info().id == "mysql")
            .unwrap();
        let cfg = ConnectionConfig {
            driver: "mysql".into(),
            host: "127.0.0.1".into(),
            port: 1,
            username: Some("u".into()),
            password: Some("p".into()),
            ..Default::default()
        };
        match d.connect(&cfg, None).await.err() {
            Some(Error::ConnectFailed(f)) => {
                assert_eq!(f.kind, dbine_driver::ConnectFailureKind::Refused, "{f:?}")
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ids_are_unique_and_kinds_match_capabilities() {
        let ds = drivers();
        let mut ids: Vec<_> = ds.iter().map(|d| d.info().id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), ds.len());
        let info = |id: &str| {
            ds.iter()
                .find(|d| d.info().id == id)
                .unwrap()
                .info()
                .clone()
        };
        assert_eq!(info("starrocks").default_port, 9030);
        assert_eq!(info("tidb").default_port, 4000);
        let mc = info("manticore");
        assert_eq!(mc.databases_label, "");
        assert_eq!(
            mc.object_kinds.iter().map(|k| k.id).collect::<Vec<_>>(),
            vec![kinds::TABLE]
        );
        assert!(info("mysql")
            .object_kinds
            .iter()
            .any(|k| k.id == kinds::TRIGGER));
        assert!(!info("tidb")
            .object_kinds
            .iter()
            .any(|k| k.id == kinds::PROCEDURE));
        for (id, seq) in [
            ("mariadb", true),
            ("tidb", true),
            ("oceanbase", true),
            ("databend", true),
            ("mysql", false),
            ("starrocks", false),
        ] {
            assert_eq!(
                info(id)
                    .object_kinds
                    .iter()
                    .any(|k| k.id == kinds::SEQUENCE),
                seq,
                "{id}"
            );
        }
    }

    #[test]
    fn syntax_errors_point_at_the_text() {
        let sql = "select 1,\n  frm t\nwhere x";
        let m = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 't\nwhere x' at line 2";
        assert_eq!(
            error_position(sql, m),
            (Some(sql.find("t\nwhere").unwrap()), Some(2))
        );
        // Nothing quoted: the statement ended too soon.
        let m = "You have an error in your SQL syntax; check the manual that corresponds to your MariaDB server version for the right syntax to use near '' at line 1";
        assert_eq!(error_position("select (1  ", m), (Some(9), Some(1)));
        // Quotes inside the quoted text.
        let sql = "insert into t values ('it''s' x)";
        let m = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'x)' at line 1";
        assert_eq!(error_position(sql, m), (Some(sql.len() - 2), Some(1)));
        let m = "[parser:1064]You have an error in your SQL syntax; check the manual that corresponds to your TiDB version for the right syntax to use line 1 column 11 near \"frm t\" ";
        assert_eq!(error_position("select 1, frm t", m), (Some(10), Some(1)));
        assert_eq!(
            error_position("select 1", "Table 'a.b' doesn't exist"),
            (None, None)
        );
        // A line past the text: the line alone.
        assert_eq!(error_position("x", "near 'y' at line 3"), (None, Some(3)));
        // A short tail that also shows up earlier on its line: the tail wins.
        let sql = "SELECT a FROM emp e\nWHERE e.id = 1 e";
        let m = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'e' at line 2";
        assert_eq!(error_position(sql, m), (Some(sql.len() - 1), Some(2)));
        let sql = "SELECT 'x' AS x, 'x' AS y x";
        let m = "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'x' at line 1";
        assert_eq!(error_position(sql, m), (Some(sql.len() - 1), Some(1)));
    }

    #[test]
    fn server_errors_keep_number_state_and_position() {
        let server = |code: u16, state: &str, message: &str| {
            mysql_async::Error::Server(mysql_async::ServerError {
                code,
                state: state.into(),
                message: message.into(),
            })
        };
        match stmt_err("selec 1", server(1064, "42000", "You have an error in your SQL syntax; check the manual that corresponds to your MySQL server version for the right syntax to use near 'selec 1' at line 1")) {
            Error::Statement(e) => {
                assert_eq!((e.code.as_deref(), e.sqlstate.as_deref(), e.offset, e.line, e.fatal), (Some("1064"), Some("42000"), Some(0), Some(1), false));
            }
            other => panic!("{other:?}"),
        }
        match stmt_err("x", server(1146, "42S02", "Table 'd.x' doesn't exist")) {
            Error::Statement(e) => assert_eq!(
                (e.code.as_deref(), e.sqlstate.as_deref(), e.line),
                (Some("1146"), Some("42S02"), None)
            ),
            other => panic!("{other:?}"),
        }
        // HY000 says nothing; a shutdown ends the script.
        match stmt_err("x", server(1053, "HY000", "Server shutdown in progress")) {
            Error::Statement(e) => assert!(e.sqlstate.is_none() && e.fatal),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            stmt_err(
                "x",
                server(1317, "70100", "Query execution was interrupted")
            ),
            Error::Cancelled
        ));
    }

    #[test]
    fn scripts_run_statement_by_statement_and_stop_on_errors() {
        let ds = drivers();
        let get = |id: &str| ds.iter().find(|d| d.info().id == id).unwrap();
        for d in &ds {
            assert_eq!(d.script_mode(), ScriptMode::PerStatement, "{}", d.info().id);
            assert!(!d.script_defaults().continue_on_error);
            assert!(d.script_defaults().confirm_unsafe_dml);
        }
        for (id, tx) in [
            ("mysql", true),
            ("mariadb", true),
            ("tidb", true),
            ("aurora-mysql", true),
            ("starrocks", false),
            ("manticore", false),
            ("greptimedb", false),
        ] {
            assert_eq!(get(id).supports_manual_transactions(), tx, "{id}");
        }
        let script = "DELIMITER //\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END//\nDELIMITER ;\nCALL p(); # done\nSELECT 'a;b'";
        let units = get("mysql").split_script(script);
        let kinds: Vec<_> = units.iter().map(|u| u.kind).collect();
        use dbine_driver::StatementKind::*;
        assert_eq!(
            kinds.iter().filter(|k| **k != ClientCommand).count(),
            3,
            "{units:?}"
        );
        assert!(
            units
                .iter()
                .any(|u| u.text == "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT 2; END"),
            "{units:?}"
        );
        // Manticore: comments don't split, no DELIMITER.
        let units = get("manticore").split_script("SELECT 1 /* ; */; -- x;\nSELECT 2");
        assert_eq!(units.len(), 2, "{units:?}");
    }

    /// The typed scripts write a JSON column's array as its JSON text, a
    /// vector column's text value as the engine's vector literal, and an
    /// engine list's array as its array literal; untyped, as before.
    #[test]
    fn typed_scripts_write_each_column_as_its_type() {
        use dbine_driver::{ResultColumn, RowChange, VectorElement, VectorMeta};
        use serde_json::json;
        let get = |id: &str| drivers().into_iter().find(|d| d.info().id == id).unwrap();
        let t = ObjectRef {
            kind: kinds::TABLE.into(),
            schema: None,
            name: "t".into(),
        };
        let row = vec![json!(1), json!([1, 2.5]), json!([1, 2]), json!("[0.5, 0]")];
        let names: Vec<String> = ["id", "v", "j", "w"].map(String::from).to_vec();
        let insert = |id: &str, types: [&str; 4]| {
            let cols: Vec<ResultColumn> = names
                .iter()
                .zip(types)
                .map(|(n, ty)| ResultColumn::new(n.clone(), ty))
                .collect();
            get(id)
                .insert_script_typed(&t, &cols, std::slice::from_ref(&row))
                .unwrap()
        };
        let cases: &[(&str, [&str; 4], &str)] = &[
            (
                "mysql",
                ["int", "vector(2)", "json", "vector(2)"],
                "(1, STRING_TO_VECTOR('[1,2.5]'), '[1,2]', STRING_TO_VECTOR('[0.5,0]'))",
            ),
            (
                "mariadb",
                ["int(11)", "vector(2)", "longtext", "vector(2)"],
                "(1, VEC_FromText('[1,2.5]'), '[1,2]', VEC_FromText('[0.5,0]'))",
            ),
            (
                "tidb",
                ["int", "vector", "json", "vector(2)"],
                "(1, '[1,2.5]', '[1,2]', '[0.5,0]')",
            ),
            (
                "doris",
                ["INT", "ARRAY<FLOAT>", "JSON", "array<float>"],
                "(1, [1,2.5], '[1,2]', [0.5,0])",
            ),
            (
                "starrocks",
                ["int", "array<int(11)>", "varchar(65533)", "ARRAY<FLOAT>"],
                "(1, [1,2.5], '[1,2]', [0.5,0])",
            ),
            (
                "databend",
                ["Int32", "VECTOR(2)", "Variant", "VECTOR(2)"],
                "(1, [1,2.5], '[1,2]', [0.5,0])",
            ),
            (
                "greptimedb",
                ["Int32", "Vector(2)", "Json", "VECTOR(2)"],
                "(1, '[1,2.5]', '[1,2]', '[0.5,0]')",
            ),
            (
                "manticore",
                ["bigint", "mva", "json", "float_vector"],
                "(`id`, `v`, `j`, `w`) VALUES (1, (1,2.5), '[1,2]', (0.5,0))",
            ),
            // No vectors on the managed MySQL 8 products: JSON text.
            (
                "aurora-mysql",
                ["int", "json", "json", "text"],
                "(1, '[1,2.5]', '[1,2]', '[0.5, 0]')",
            ),
        ];
        for (id, types, want) in cases {
            let sql = insert(id, *types);
            assert!(sql.contains(want), "{id}: {sql}");
        }
        // Without types (or with nothing the type says), arrays are vectors.
        let untyped = get("mysql")
            .insert_script(&t, &names, std::slice::from_ref(&row))
            .unwrap();
        assert!(
            untyped.contains("STRING_TO_VECTOR('[1,2]')") && untyped.contains("'[0.5, 0]'"),
            "{untyped}"
        );
        // A result's wire types: MariaDB sends its vectors as a VAR_STRING
        // (unmarked: as without types) and its JSON as a BLOB, which never
        // holds one; MySQL 9's vectors have a wire type of their own.
        let blob = insert("mariadb", ["", "var_string", "blob", ""]);
        assert!(
            blob.contains("(1, VEC_FromText('[1,2.5]'), '[1,2]', '[0.5, 0]')"),
            "{blob}"
        );
        let wire = insert("mysql", ["longlong", "vector", "blob", "var_string"]);
        assert!(
            wire.contains("(1, STRING_TO_VECTOR('[1,2.5]'), '[1,2]', '[0.5, 0]')"),
            "{wire}"
        );
        // Manticore: a DESCRIBE's `string` and `text` take an array as its
        // JSON text; over the wire every text column is a `string`, and an
        // array goes as a multi-value, as without types.
        let described = insert("manticore", ["bigint", "mva", "string", "float_vector"]);
        assert!(
            described.contains("(1, (1,2.5), '[1,2]', (0.5,0))"),
            "{described}"
        );
        let text = insert("manticore", ["bigint", "text", "text", "string"]);
        assert!(
            text.contains("(1, '[1,2.5]', '[1,2]', '[0.5, 0]')"),
            "{text}"
        );
        let wire = insert("manticore", ["longlong", "string", "string", "string"]);
        assert!(wire.contains("(1, (1,2.5), (1,2), '[0.5, 0]')"), "{wire}");
        // A result's column marked as vectors, whatever its wire type.
        let marked = get("mariadb")
            .insert_script_typed(
                &t,
                &[ResultColumn::new("v", "var_string")
                    .with_vector(VectorMeta::dense(Some(2), VectorElement::F32))],
                &[vec![json!("[3,4]")]],
            )
            .unwrap();
        assert!(marked.contains("VEC_FromText('[3,4]')"), "{marked}");

        // Updates and deletes: types by name, in any order and case.
        let types = [
            ResultColumn::new("J", "json"),
            ResultColumn::new("v", "vector(2)"),
        ];
        let change = RowChange {
            key: vec![("id".into(), json!(7))],
            set: vec![
                ("v".into(), json!("[0.25,-4]")),
                ("j".into(), json!([1, 2])),
            ],
            row: Vec::new(),
            ..Default::default()
        };
        let up = get("mysql")
            .update_script_typed(&t, std::slice::from_ref(&change), &types)
            .unwrap();
        assert!(
            up.contains("`v` = STRING_TO_VECTOR('[0.25,-4]')") && up.contains("`j` = '[1,2]'"),
            "{up}"
        );
        let up = get("mysql")
            .update_script(&t, std::slice::from_ref(&change))
            .unwrap();
        assert!(
            up.contains("`v` = '[0.25,-4]'") && up.contains("`j` = STRING_TO_VECTOR('[1,2]')"),
            "{up}"
        );
        // Manticore: a float_vector change goes as a partial REPLACE, a JSON
        // attribute's array as its text.
        let m = get("manticore")
            .update_script_typed(
                &t,
                std::slice::from_ref(&change),
                &[
                    ResultColumn::new("v", "float_vector"),
                    ResultColumn::new("j", "json"),
                ],
            )
            .unwrap();
        assert_eq!(
            m,
            "REPLACE INTO `t` SET `v` = (0.25,-4), `j` = '[1,2]' WHERE id = 7;"
        );
        let keys = vec![vec![("j".to_string(), json!([1, 2]))]];
        let del = get("mariadb")
            .delete_script_typed(&t, &keys, &types)
            .unwrap();
        assert!(del.contains("`j` = '[1,2]'"), "{del}");
        let del = get("mariadb").delete_script(&t, &keys).unwrap();
        assert!(del.contains("`j` = VEC_FromText('[1,2]')"), "{del}");
    }

    #[test]
    fn cloud_sign_ins_match_the_product() {
        let offered = |id: &str| -> Vec<&'static str> {
            let d = drivers().into_iter().find(|d| d.info().id == id).unwrap();
            match d
                .info()
                .fields
                .iter()
                .find(|f| f.key == cloud_auth::AUTH)
                .map(|f| f.kind.clone())
            {
                Some(dbine_driver::FieldKind::Select(o)) => o.into_iter().map(|o| o.0).collect(),
                _ => vec![],
            }
        };
        assert_eq!(
            offered("mysql"),
            [
                cloud_auth::PASSWORD,
                cloud_auth::AWS,
                cloud_auth::GCP,
                cloud_auth::AZURE
            ]
        );
        assert_eq!(offered("mariadb"), [cloud_auth::PASSWORD, cloud_auth::AWS]);
        assert_eq!(
            offered("aurora-mysql"),
            [cloud_auth::PASSWORD, cloud_auth::AWS]
        );
        assert_eq!(
            offered("cloudsql-mysql"),
            [cloud_auth::PASSWORD, cloud_auth::GCP]
        );
        for id in ["tidb", "singlestore", "starrocks", "velodb", "manticore"] {
            assert!(offered(id).is_empty(), "{id}");
        }
    }

    #[test]
    fn managed_products_behave_as_their_engine() {
        let ds = drivers();
        let get = |id: &str| ds.iter().find(|d| d.info().id == id).unwrap();
        for (managed, base) in [
            ("aurora-mysql", "mysql"),
            ("cloudsql-mysql", "mysql"),
            ("velodb", "doris"),
        ] {
            let (m, b) = (get(managed), get(base));
            assert_eq!(m.info().default_port, b.info().default_port);
            assert_eq!(m.info().family, b.info().family);
            let kinds = |d: &Arc<dyn Driver>| {
                d.info()
                    .object_kinds
                    .iter()
                    .map(|k| k.id)
                    .collect::<Vec<_>>()
            };
            assert_eq!(kinds(m), kinds(b));
            assert_eq!(m.capabilities().foreign_keys, b.capabilities().foreign_keys);
            assert!(m.capabilities().monitor);
            // Managed services keep the managed help on their TLS mode.
            let mode = m.info().fields.iter().find(|f| f.key == SSL_MODE).unwrap();
            assert!(!mode.help.is_empty(), "{managed}");
            assert!(m.designer().is_some());
        }
        assert!(get("mysql")
            .info()
            .fields
            .iter()
            .any(|f| f.key == CA_CERT && f.label == "ssl-ca"));
        // MySQL 9's vectors aren't the managed MySQL 8 services'; VeloDB is Doris.
        assert!(get("mysql").capabilities().vectors);
        for managed in ["aurora-mysql", "cloudsql-mysql"] {
            let d = get(managed);
            assert!(!d.capabilities().vectors, "{managed}");
            let spec = d.designer().unwrap();
            assert!(spec.vector_indexes.is_none() && !spec.data_types.contains(&"vector(1536)"));
            // A JSON array is a JSON value there, as before MySQL 9's vectors.
            let t = ObjectRef {
                kind: "table".into(),
                schema: None,
                name: "t".into(),
            };
            let ins = d
                .insert_script(&t, &["j".into()], &[vec![serde_json::json!([1, 2, 3])]])
                .unwrap();
            assert!(ins.contains("('[1,2,3]')"), "{managed}: {ins}");
            let up = d
                .update_script(
                    &t,
                    &[dbine_driver::RowChange {
                        key: vec![("id".into(), serde_json::json!(1))],
                        set: vec![("j".into(), serde_json::json!([1, 2]))],
                        row: Vec::new(),
                        ..Default::default()
                    }],
                )
                .unwrap();
            assert!(
                up.contains("= '[1,2]'") && !up.contains("STRING_TO_VECTOR"),
                "{managed}: {up}"
            );
            let del = d
                .delete_script(&t, &[vec![("j".into(), serde_json::json!([1]))]])
                .unwrap();
            assert!(!del.contains("STRING_TO_VECTOR"), "{managed}: {del}");
        }
        assert!(get("mysql")
            .insert_script(
                &ObjectRef {
                    kind: "table".into(),
                    schema: None,
                    name: "t".into(),
                },
                &["v".into()],
                &[vec![serde_json::json!([1, 2, 3])]]
            )
            .unwrap()
            .contains("STRING_TO_VECTOR('[1,2,3]')"));
        assert!(get("velodb").capabilities().vectors);
        assert!(get("velodb").designer().unwrap().vector_indexes.is_some());
    }

    #[test]
    fn every_variant_declares_its_engines_tls_options() {
        for v in Variant::ALL {
            let info = Variant::info(v);
            assert!(info.fields.iter().all(|f| !f.is_legacy_tls()), "{v:?}");
            assert_eq!(info.tls, TlsSupport::Configurable);
            let keys: Vec<_> = info
                .fields
                .iter()
                .filter(|f| f.tls.is_some())
                .map(|f| f.key)
                .collect();
            if v.mariadb_tls() {
                assert_eq!(keys, [SSL, SSL_VERIFY_SERVER_CERT, CA_CERT], "{v:?}");
            } else {
                assert_eq!(keys, [SSL_MODE, CA_CERT], "{v:?}");
                let mode = info.fields.iter().find(|f| f.key == SSL_MODE).unwrap();
                assert_eq!(
                    mode.default,
                    if v == Variant::CloudSqlMySql {
                        "VERIFY_CA"
                    } else {
                        "VERIFY_IDENTITY"
                    }
                );
            }
        }
    }

    fn tls_cfg(options: &[(&str, &str)]) -> ConnectionConfig {
        legacy_cfg(true, false, options)
    }

    fn legacy_cfg(encrypt: bool, trust: bool, options: &[(&str, &str)]) -> ConnectionConfig {
        let mut cfg = ConnectionConfig {
            host: "db.example.com".into(),
            encrypt,
            trust_server_certificate: trust,
            ..Default::default()
        };
        for (k, v) in options {
            cfg.options.insert((*k).into(), (*v).into());
        }
        cfg
    }

    /// What reaches mysql_async: no TLS, or the TLS options' getters.
    #[derive(Debug, PartialEq, Eq)]
    struct Seen {
        accept_invalid: bool,
        skip_domain: bool,
        no_system_roots: bool,
        roots: usize,
        name: Option<String>,
    }

    fn seen(product: Variant, cfg: &ConnectionConfig) -> Result<Option<Seen>> {
        let level = tls_level(product, cfg)?;
        if level == TlsLevel::Off {
            return Ok(None);
        }
        let s = ssl_opts(product, cfg, level)?;
        Ok(Some(Seen {
            accept_invalid: s.accept_invalid_certs(),
            skip_domain: s.skip_domain_validation(),
            no_system_roots: s.disable_built_in_roots(),
            roots: s.root_certs().len(),
            name: s.tls_hostname_override().map(str::to_string),
        }))
    }

    fn tls(
        accept_invalid: bool,
        skip_domain: bool,
        no_system_roots: bool,
        roots: usize,
    ) -> Option<Seen> {
        Some(Seen {
            accept_invalid,
            skip_domain,
            no_system_roots,
            roots,
            name: None,
        })
    }

    /// A connection saved before the TLS options gets what it got before,
    /// for each `(encrypt, trust_server_certificate)` pair: ff and ft
    /// plaintext, tf verified (Cloud SQL with its CA: the chain only, that
    /// CA only), tt TLS without checks; Aurora adds the RDS CAs.
    #[test]
    fn legacy_connections_keep_their_tls() {
        let pairs = [(false, false), (false, true), (true, false), (true, true)];
        for v in Variant::ALL {
            let rds = usize::from(v == Variant::AuroraMySql);
            let want = [
                None,
                None,
                tls(false, false, false, rds),
                tls(true, true, false, rds),
            ];
            for (i, (e, t)) in pairs.into_iter().enumerate() {
                assert_eq!(
                    seen(v, &legacy_cfg(e, t, &[])).unwrap(),
                    want[i],
                    "{v:?} encrypt={e} trust={t}"
                );
            }
            let want = [
                None,
                None,
                tls(false, false, false, 1),
                tls(true, true, false, 1),
            ];
            let want_cloud_sql = tls(false, true, true, 1);
            for (i, (e, t)) in pairs.into_iter().enumerate() {
                let got = seen(v, &legacy_cfg(e, t, &[(CA_CERT, "/ca.pem")])).unwrap();
                if v == Variant::CloudSqlMySql && i == 2 {
                    assert_eq!(got, want_cloud_sql);
                } else {
                    assert_eq!(got, want[i], "{v:?} ca encrypt={e} trust={t}");
                }
            }
        }
        // A cloud sign-in went verified even with encrypt off, and refused
        // "trust the server certificate".
        for (e, t) in pairs {
            let cfg = legacy_cfg(e, t, &[(cloud_auth::AUTH, cloud_auth::AWS)]);
            if t {
                assert!(matches!(
                    seen(Variant::MySql, &cfg),
                    Err(Error::AuthFailed(_))
                ));
            } else {
                assert_eq!(
                    seen(Variant::MySql, &cfg).unwrap(),
                    tls(false, false, false, 1)
                );
            }
        }
        // The values the form shows for those pairs.
        let mysql = Variant::MySql.tls_fields();
        let maria = Variant::MariaDb.tls_fields();
        let shown = |f: &Field| -> Vec<String> {
            pairs
                .iter()
                .map(|(e, t)| legacy_cfg(*e, *t, &[]).tls_value(f).unwrap().to_string())
                .collect()
        };
        assert_eq!(
            shown(&mysql[0]),
            ["DISABLED", "DISABLED", "VERIFY_IDENTITY", "REQUIRED"]
        );
        assert_eq!(shown(&maria[0]), ["false", "false", "true", "true"]);
        assert_eq!(shown(&maria[1]), ["true", "true", "true", "false"]);
    }

    /// A new connection's defaults verify the certificate.
    #[test]
    fn new_connections_verify() {
        for v in Variant::ALL {
            let fields = v.tls_fields();
            let mut options: Vec<(&str, &str)> = fields
                .iter()
                .filter(|f| !f.default.is_empty())
                .map(|f| (f.key, f.default))
                .collect();
            if v == Variant::CloudSqlMySql {
                // VERIFY_CA needs the instance's server-ca.pem.
                assert!(seen(v, &legacy_cfg(false, false, &options)).is_err());
                options.push((CA_CERT, "/server-ca.pem"));
            }
            let cfg = legacy_cfg(false, false, &options);
            let s = seen(v, &cfg).unwrap().unwrap();
            assert!(!s.accept_invalid, "{v:?}");
            assert!(
                cfg.tls_level(&fields).is_some_and(|l| l.verified()),
                "{v:?}"
            );
            if v == Variant::CloudSqlMySql {
                assert!(s.skip_domain && s.no_system_roots && s.roots == 1);
            } else {
                assert!(!s.skip_domain && !s.no_system_roots, "{v:?}");
            }
        }
    }

    #[test]
    fn saved_options_mean_what_the_clients_mean() {
        let v = Variant::MySql;
        let get = |o: &[(&str, &str)]| seen(v, &legacy_cfg(true, false, o));
        assert_eq!(get(&[(SSL_MODE, "DISABLED")]).unwrap(), None);
        assert_eq!(
            get(&[(SSL_MODE, "PREFERRED")]).unwrap(),
            tls(true, true, false, 0)
        );
        assert_eq!(
            get(&[(SSL_MODE, "REQUIRED")]).unwrap(),
            tls(true, true, false, 0)
        );
        assert!(matches!(
            get(&[(SSL_MODE, "VERIFY_CA")]),
            Err(Error::Connect(_))
        ));
        assert_eq!(
            get(&[(SSL_MODE, "VERIFY_CA"), (CA_CERT, "/ca.pem")]).unwrap(),
            tls(false, true, true, 1)
        );
        assert_eq!(
            get(&[(SSL_MODE, "verify_identity"), (CA_CERT, "/ca.pem")]).unwrap(),
            tls(false, false, false, 1)
        );
        assert!(get(&[(SSL_MODE, "ALLOW")]).is_err());
        // Aurora: the RDS CAs for VERIFY_CA when there's no file.
        assert_eq!(
            seen(
                Variant::AuroraMySql,
                &legacy_cfg(false, false, &[(SSL_MODE, "VERIFY_CA")])
            )
            .unwrap(),
            tls(false, true, true, 1)
        );
        // A cloud sign-in needs a verified mode.
        for mode in ["DISABLED", "PREFERRED", "REQUIRED"] {
            assert!(
                matches!(
                    get(&[(SSL_MODE, mode), (cloud_auth::AUTH, cloud_auth::AZURE)]),
                    Err(Error::AuthFailed(_))
                ),
                "{mode}"
            );
        }
        // MariaDB's names.
        let m = |o: &[(&str, &str)]| seen(Variant::MariaDb, &legacy_cfg(true, true, o));
        assert_eq!(m(&[(SSL, "false")]).unwrap(), None);
        assert_eq!(
            m(&[(SSL, "true"), (SSL_VERIFY_SERVER_CERT, "true")]).unwrap(),
            tls(false, false, false, 0)
        );
        assert_eq!(
            m(&[(SSL, "true"), (SSL_VERIFY_SERVER_CERT, "false")]).unwrap(),
            tls(true, true, false, 0)
        );
        assert!(matches!(
            seen(
                Variant::MariaDb,
                &legacy_cfg(
                    true,
                    false,
                    &[
                        (SSL, "true"),
                        (SSL_VERIFY_SERVER_CERT, "false"),
                        (cloud_auth::AUTH, cloud_auth::AWS)
                    ]
                )
            ),
            Err(Error::AuthFailed(_))
        ));
    }

    /// Whenever the certificate's name isn't checked, only the given CA
    /// anchors the chain (no system roots).
    #[test]
    fn relaxed_hostname_checks_trust_only_the_given_ca() {
        let cases = [
            (Variant::CloudSqlMySql, tls_cfg(&[(CA_CERT, "/ca.pem")])),
            (
                Variant::MySql,
                tls_cfg(&[(CA_CERT, "/ca.pem"), (cloud_auth::AUTH, cloud_auth::GCP)]),
            ),
            (
                Variant::MySql,
                tls_cfg(&[
                    (CA_CERT, "/ca.pem"),
                    (cloud_auth::AUTH, cloud_auth::GCP),
                    (cloud_auth::ORIGIN_HOST, "10.0.0.5"),
                ]),
            ),
            (
                Variant::MySql,
                tls_cfg(&[(SSL_MODE, "VERIFY_CA"), (CA_CERT, "/ca.pem")]),
            ),
        ];
        for (v, cfg) in cases {
            let s = seen(v, &cfg).unwrap().unwrap();
            assert_eq!(Some(s), tls(false, true, true, 1), "{v:?}");
        }
    }

    /// Through an SSH tunnel the client dials 127.0.0.1, but the name
    /// checked is the real server's, with or without a cloud sign-in.
    #[test]
    fn a_tunnel_checks_the_real_server_name() {
        for auth in ["", cloud_auth::AWS, cloud_auth::AZURE, cloud_auth::GCP] {
            let mut cfg = tls_cfg(&[(cloud_auth::ORIGIN_HOST, " db.example.com ")]);
            if !auth.is_empty() {
                cfg.options.insert(cloud_auth::AUTH.into(), auth.into());
            }
            cfg.host = "127.0.0.1".into();
            let s = seen(Variant::MySql, &cfg).unwrap().unwrap();
            assert!(!s.skip_domain, "{auth}");
            assert_eq!(s.name.as_deref(), Some("db.example.com"), "{auth}");
        }
        // Not tunnelled: the host dialed.
        assert_eq!(
            seen(Variant::MySql, &tls_cfg(&[])).unwrap().unwrap().name,
            None
        );
    }

    #[test]
    fn tls_failures_name_the_option_to_change() {
        let e = connect_error(
            mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer),
            false,
        );
        assert!(
            matches!(&e, Error::ConnectFailed(f) if f.kind == dbine_driver::ConnectFailureKind::TlsNotOffered
                && f.message.contains("ssl-mode=PREFERRED")),
            "{e:?}"
        );
        let e = connect_error(
            mysql_async::Error::Driver(mysql_async::DriverError::NoClientSslFlagFromServer),
            true,
        );
        assert!(e.to_string().contains("desmarcá ssl"), "{e}");
    }
}
