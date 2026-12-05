//! "Comparar configuración" (docs/config-compare.md) on the ODBC presets
//! whose engine reports its configuration through SQL
//! ([`dbine_driver::Session::server_settings`],
//! [`dbine_driver::Driver::settings_script`]), each from its own catalog:
//!
//! - **Db2 LUW:** `SYSIBMADM.DBMCFG` (instance), `SYSIBMADM.DBCFG` (the
//!   database), the profile registry (`SYSIBMADM.REG_VARIABLES`), edition
//!   and features (`ENV_PROD_INFO`, `ENV_FEATURE_INFO`) and the federation
//!   wrappers; script `ADMIN_CMD('UPDATE DBM CFG / DB CFG …')`.
//! - **Db2 for i:** the system values (`QSYS2.SYSTEM_VALUE_INFO`), licensed
//!   products and PTF groups; script `CHGSYSVAL` through `QSYS2.QCMDEXC`.
//! - **Db2 for z/OS:** the subsystem parameters (DSNZPARM) from
//!   `SYSPROC.ADMIN_INFO_SYSPARM`; no script (they're assembled).
//! - **SAP ASE:** `sysconfigures` + `syscurconfigs` and the database's
//!   `sp_dboption`s; script `sp_configure`, `sp_dboption`.
//! - **SQL Anywhere:** server properties (`sa_eng_properties`), the
//!   database's PUBLIC options (`SYSOPTIONS`) and creation properties;
//!   script `sa_server_option`, `SET OPTION PUBLIC.…`.
//! - **Informix / GBase 8s:** `sysmaster:sysconfig`, the database's logging
//!   mode and its DataBlade modules; script through the SQL admin API
//!   (`task('onmode', 'wf', …)`, `task('alter logmode', …)`).
//! - **Vertica:** `CONFIGURATION_PARAMETERS`, licenses and libraries;
//!   script `ALTER DATABASE DEFAULT SET / CLEAR PARAMETER`.
//! - **Exasol:** `EXA_PARAMETERS`; script `ALTER SYSTEM SET`.
//! - **Teradata:** `DBC.DBCInfoV` and the database's space, fallback and
//!   map (`DBC.DatabasesV`); script `MODIFY DATABASE`.
//! - **Altibase:** `V$PROPERTY`; **Machbase:** `V$PROPERTY`; script `ALTER
//!   SYSTEM SET`.
//! - **Dameng:** `V$DM_INI`; script `SP_SET_PARA_VALUE` and its kin.
//! - **Hive, Spark, Kyuubi, Impala:** the session's view of the server's
//!   configuration (`SET -v`, `SET ALL`); script `SET`, which only lasts the
//!   session (said in a note and a warning).
//! - **MonetDB:** `sys.environment` (read only). **Virtuoso:**
//!   `virtuoso.ini` through `cfg_item_value` and its kin, VAD packages;
//!   script `cfg_write`. **CUBRID:** `GET SYSTEM PARAMETERS`; script `SET
//!   SYSTEM PARAMETERS`. **NuoDB:** `SYSTEM.PROPERTIES`; script `SET SYSTEM
//!   PROPERTY`. **SQream:** `sqream_catalog.parameters`; script `ALTER
//!   SYSTEM SET / RESET`. **MaxDB:** `SYSINFO.ACTIVECONFIGURATION` (or
//!   `DBPARAMETERS`), **OpenEdge:** `_DbParams` / `_Startup`, **Ingres:**
//!   `iidbcapabilities`, **Ignite 2:** `SYS.CONFIGURATION`: read only.
//!
//! The rest can't ([`unsupported_reason`] says why, in Spanish). What the
//! user can't read becomes a note; only a lost connection is an error.

mod ase;
mod db2;
mod hadoop;
mod informix;
mod misc;
mod sql_misc;
mod sqla;
mod virtuoso;

use crate::design::{eng, Eng};
use crate::monitor::Set;
use crate::presets::Preset;
use dbine_driver::settings::{
    ExtensionChange, ServerSettings, Setting, SettingChange, SettingsChanges, SCOPE_DATABASE,
    SCOPE_SERVER,
};
use dbine_driver::{Error, Result, SyncScript};

/// Where the SQL goes: the ODBC connection, or canned sets in tests.
pub trait Source {
    /// The first result set of `sql` (empty when it has none), with text
    /// parameters bound in order.
    fn query(&mut self, sql: &str, params: &[&str]) -> Result<Set>;
    /// A CALL with `ins` input markers followed by `outs` output ones: its
    /// first result set and the output values.
    fn call(
        &mut self,
        sql: &str,
        ins: &[Option<&str>],
        outs: usize,
    ) -> Result<(Set, Vec<Option<String>>)>;
}

impl Source for crate::ConnSource<'_> {
    fn query(&mut self, sql: &str, params: &[&str]) -> Result<Set> {
        crate::jobs::JobSource::query(self, sql, params)
    }

    fn call(
        &mut self,
        sql: &str,
        ins: &[Option<&str>],
        outs: usize,
    ) -> Result<(Set, Vec<Option<String>>)> {
        use crate::odbc::CallParam;
        let mut params: Vec<CallParam> = ins.iter().map(|v| CallParam::In(*v)).collect();
        params.extend((0..outs).map(|_| CallParam::Out));
        let st = self.c.stmt(self.slot)?;
        let (set, outs) = st.exec_call_set(sql, &params)?;
        Ok((
            Set {
                cols: set.cols,
                rows: set.rows,
            },
            outs,
        ))
    }
}

/// What the readers need to know about the session.
pub struct Ctx {
    /// SQL_DBMS_VER, when the engine's own version can't be read.
    pub version: String,
}

/// Why a preset can't compare its configuration, in Spanish (for the error
/// and the docs). `None`: it can.
pub fn unsupported_reason(p: &Preset) -> Option<&'static str> {
    Some(match eng(p) {
        Eng::Db2
        | Eng::Db2i
        | Eng::Db2zos
        | Eng::Ase
        | Eng::Sqla
        | Eng::Informix
        | Eng::Vertica
        | Eng::Exasol
        | Eng::Teradata
        | Eng::Altibase
        | Eng::Machbase
        | Eng::Dameng
        | Eng::Hive
        | Eng::Spark
        | Eng::Impala
        | Eng::MonetDb
        | Eng::Virtuoso
        | Eng::Cubrid
        | Eng::NuoDb
        | Eng::Sqream
        | Eng::MaxDb
        | Eng::OpenEdge
        | Eng::Ingres
        | Eng::Ignite => return None,
        Eng::Generic | Eng::SqlServer => {
            "el preset ODBC genérico no conoce el catálogo de configuración del motor: usá el preset del motor"
        }
        Eng::Access | Eng::DBase => "es una base de archivos sin servidor: no tiene configuración de servidor",
        Eng::NetSuite => {
            "SuiteAnalytics Connect es un servicio de solo lectura de NetSuite: no expone su configuración"
        }
        Eng::Netezza => {
            "Netezza guarda su configuración en el registro del sistema (nzsystem showRegistry) y SHOW SYSTEM DEFAULT \
             responde con avisos, no con filas: no se lee por SQL"
        }
        Eng::Iris => {
            "la configuración de IRIS y Caché (el archivo .cpf) se lee con las clases Config de ObjectScript en el \
             namespace %SYS o el Portal de administración: no tiene vistas SQL"
        }
        Eng::Zen => "Actian Zen se configura con Zen Control Center o bcfg (DTI): no expone su configuración por SQL",
        Eng::Mimer => {
            "la configuración de Mimer SQL (el archivo multidefs) se cambia con mimcontrol: no se lee por SQL"
        }
        Eng::HeavyDb => {
            "la configuración de HeavyDB (heavy.conf o las opciones de heavydb) no se lee por SQL"
        }
        Eng::Ignite3 => {
            "la configuración de Ignite 3 (clúster y nodos, en HOCON) se lee con la CLI o la API REST, no por SQL"
        }
        Eng::Ocient => {
            "Ocient no documenta una vista SQL con su configuración: se administra con sus herramientas de sistema"
        }
    })
}

pub fn supported(p: &Preset) -> bool {
    unsupported_reason(p).is_none()
}

/// The engine has statements that change its settings
/// ([`dbine_driver::Driver::supports_settings_script`]).
pub fn scripts(p: &Preset) -> bool {
    supported(p)
        && !matches!(
            eng(p),
            Eng::Db2zos | Eng::MonetDb | Eng::MaxDb | Eng::OpenEdge | Eng::Ingres | Eng::Ignite
        )
}

/// The configuration of the server behind `p` and, when `database` is
/// given, of the session's database.
pub fn read(
    p: &Preset,
    src: &mut dyn Source,
    ctx: &Ctx,
    database: Option<&str>,
) -> Result<ServerSettings> {
    if let Some(why) = unsupported_reason(p) {
        return Err(Error::Unsupported(why.into()));
    }
    let mut r = Reader::new(src);
    let db = database.filter(|d| !d.trim().is_empty());
    match eng(p) {
        Eng::Db2 => db2::read_luw(&mut r, db)?,
        Eng::Db2i => db2::read_i(&mut r)?,
        Eng::Db2zos => db2::read_zos(&mut r)?,
        Eng::Ase => ase::read(&mut r, db)?,
        Eng::Sqla => sqla::read(&mut r, db.is_some())?,
        Eng::Informix => informix::read(&mut r, db)?,
        Eng::Vertica => sql_misc::vertica_read(&mut r)?,
        Eng::Exasol => sql_misc::exasol_read(&mut r)?,
        Eng::Teradata => sql_misc::teradata_read(&mut r, db)?,
        Eng::Altibase => sql_misc::altibase_read(&mut r)?,
        Eng::Machbase => sql_misc::machbase_read(&mut r)?,
        Eng::Dameng => sql_misc::dameng_read(&mut r)?,
        Eng::Hive => hadoop::read(&mut r, hadoop::Flavor::Hive)?,
        Eng::Spark => hadoop::read(&mut r, hadoop::Flavor::Spark)?,
        Eng::Impala => hadoop::read(&mut r, hadoop::Flavor::Impala)?,
        Eng::Virtuoso => virtuoso::read(&mut r)?,
        Eng::MonetDb => misc::monetdb_read(&mut r)?,
        Eng::Cubrid => misc::cubrid_read(&mut r)?,
        Eng::NuoDb => misc::nuodb_read(&mut r)?,
        Eng::Sqream => misc::sqream_read(&mut r)?,
        Eng::MaxDb => misc::maxdb_read(&mut r)?,
        Eng::OpenEdge => misc::openedge_read(&mut r)?,
        Eng::Ingres => misc::ingres_read(&mut r, db.is_some())?,
        Eng::Ignite => misc::ignite_read(&mut r)?,
        _ => {}
    }
    let mut out = r.out;
    if out.version.trim().is_empty() {
        out.version = ctx.version.trim().to_string();
    }
    Ok(out)
}

/// The statements that give the server (and `changes.database`) the
/// settings and extensions in `changes`.
pub fn script(p: &Preset, changes: &SettingsChanges) -> Result<SyncScript> {
    if !scripts(p) {
        return Err(Error::Unsupported(
            unsupported_reason(p)
                .unwrap_or("este motor no cambia su configuración por SQL: no genera scripts de configuración")
                .into(),
        ));
    }
    let mut out = SyncScript::default();
    match eng(p) {
        Eng::Db2 => db2::script_luw(changes, &mut out),
        Eng::Db2i => db2::script_i(changes, &mut out),
        Eng::Ase => ase::script(changes, &mut out),
        Eng::Sqla => sqla::script(changes, &mut out),
        Eng::Informix => informix::script(changes, &mut out),
        Eng::Vertica => sql_misc::vertica_script(changes, &mut out),
        Eng::Exasol => sql_misc::exasol_script(changes, &mut out),
        Eng::Teradata => sql_misc::teradata_script(changes, &mut out),
        Eng::Altibase => sql_misc::altibase_script(changes, &mut out),
        Eng::Machbase => sql_misc::machbase_script(changes, &mut out),
        Eng::Dameng => sql_misc::dameng_script(changes, &mut out),
        Eng::Hive => hadoop::script(hadoop::Flavor::Hive, changes, &mut out),
        Eng::Spark => hadoop::script(hadoop::Flavor::Spark, changes, &mut out),
        Eng::Impala => hadoop::script(hadoop::Flavor::Impala, changes, &mut out),
        Eng::Virtuoso => virtuoso::script(changes, &mut out),
        Eng::Cubrid => misc::cubrid_script(changes, &mut out),
        Eng::NuoDb => misc::nuodb_script(changes, &mut out),
        Eng::Sqream => misc::sqream_script(changes, &mut out),
        _ => {}
    }
    Ok(out)
}

// ------------------------------------------------------------------ reading

/// A failure that ends the session (a lost connection): the only one that
/// stays an error.
fn lost(e: &Error) -> bool {
    e.ends_script() || matches!(e, Error::State(_))
}

/// The first line of an error, cut.
fn short(e: &Error) -> String {
    let s = e.to_string();
    let s = s.lines().next().unwrap_or("").trim();
    if s.chars().count() > 200 {
        format!("{}…", s.chars().take(200).collect::<String>())
    } else {
        s.to_string()
    }
}

/// The reply being built and the queries it runs.
pub(crate) struct Reader<'a> {
    src: &'a mut dyn Source,
    pub out: ServerSettings,
}

impl<'a> Reader<'a> {
    pub fn new(src: &'a mut dyn Source) -> Self {
        Reader {
            src,
            out: ServerSettings::default(),
        }
    }

    /// The rows of `sql`, or `None` with a note naming `what` when the
    /// server refuses it (no grant, a view this release lacks).
    pub fn q(&mut self, what: &str, sql: &str, params: &[&str]) -> Result<Option<Set>> {
        match self.src.query(sql, params) {
            Ok(s) => Ok(Some(s)),
            Err(e) if lost(&e) => Err(e),
            Err(e) => {
                self.note(format!("No se pudo leer {what}: {}", short(&e)));
                Ok(None)
            }
        }
    }

    /// [`Self::q`] without the note (optional reads).
    pub fn q_quiet(&mut self, sql: &str, params: &[&str]) -> Result<Option<Set>> {
        match self.src.query(sql, params) {
            Ok(s) => Ok(Some(s)),
            Err(e) if lost(&e) => Err(e),
            Err(e) => {
                tracing::debug!("odbc settings: {sql}: {e}");
                Ok(None)
            }
        }
    }

    /// A CALL's first result set and output values, or `None` with a note.
    pub fn call(
        &mut self,
        what: &str,
        sql: &str,
        ins: &[Option<&str>],
        outs: usize,
    ) -> Result<Option<(Set, Vec<Option<String>>)>> {
        match self.src.call(sql, ins, outs) {
            Ok(r) => Ok(Some(r)),
            Err(e) if lost(&e) => Err(e),
            Err(e) => {
                self.note(format!("No se pudo leer {what}: {}", short(&e)));
                Ok(None)
            }
        }
    }

    pub fn note(&mut self, s: impl Into<String>) {
        let s = s.into();
        if !self.out.notes.contains(&s) {
            self.out.notes.push(s);
        }
    }

    /// Adds `s` (sealed when `secret`) unless a setting of its scope and
    /// name is already there (one row per node or member).
    pub fn push(&mut self, mut s: Setting, secret: bool) {
        if self
            .out
            .settings
            .iter()
            .any(|x| x.scope == s.scope && x.name == s.name)
        {
            return;
        }
        if secret {
            s.seal();
        }
        self.out.settings.push(s);
    }
}

/// The cell at column `i` of row `row`, trimmed, `None` when blank.
fn at(s: &Set, row: usize, i: usize) -> Option<&str> {
    s.rows
        .get(row)?
        .get(i)?
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
}

/// The cell of the first of `names` the set has.
fn pick<'s>(s: &'s Set, row: usize, names: &[&str]) -> Option<&'s str> {
    names.iter().find(|n| s.has(n)).and_then(|n| s.get(row, n))
}

/// An owned cell.
fn cell(s: &Set, row: usize, name: &str) -> Option<String> {
    s.get(row, name).map(str::to_string)
}

/// A value's kind, from its text: `ON`/`OFF`, `YES`/`NO`, `TRUE`/`FALSE`
/// are `bool`, whole numbers `integer`, other numbers `real`, the rest
/// `string`.
fn kind_of(value: &str) -> Option<String> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    Some(
        if matches!(
            v.to_ascii_lowercase().as_str(),
            "on" | "off" | "yes" | "no" | "true" | "false"
        ) {
            "bool"
        } else if v.parse::<i64>().is_ok() {
            "integer"
        } else if v.parse::<f64>().is_ok() && v.chars().any(|c| c.is_ascii_digit()) {
            "real"
        } else {
            "string"
        }
        .into(),
    )
}

/// Whether the lower-cased `name` contains any of `words`.
fn has_any(name: &str, words: &[&str]) -> bool {
    let n = name.to_ascii_lowercase();
    words.iter().any(|w| n.contains(w))
}

/// Words that mark a setting whose value may be a password or a key.
const SECRET_WORDS: &[&str] = &[
    "password",
    "passwd",
    "pswd",
    "passphrase",
    "secret",
    "credential",
    "token",
];

fn secret_name(name: &str) -> bool {
    has_any(name, SECRET_WORDS)
}

// ------------------------------------------------------------------ scripts

/// `'text'`, doubling embedded quotes.
fn lit(v: &str) -> String {
    dbine_driver::settings::quote(v)
}

/// A number as it is, anything else as a literal.
fn num_or_lit(v: &str) -> String {
    let t = v.trim();
    if !t.is_empty() && t.parse::<f64>().is_ok() && !t.contains(['e', 'E', 'n', 'N', 'i', 'I']) {
        t.to_string()
    } else {
        lit(v)
    }
}

/// A name made only of letters, digits and `extra`: safe in a statement
/// without quotes.
fn plain(name: &str, extra: &[char]) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || extra.contains(&c))
}

/// The warnings every script shares.
struct Warn<'a> {
    out: &'a mut SyncScript,
    restart: Vec<String>,
}

impl<'a> Warn<'a> {
    fn new(out: &'a mut SyncScript) -> Self {
        Warn {
            out,
            restart: Vec::new(),
        }
    }

    fn push(&mut self, s: impl Into<String>) {
        let s = s.into();
        if !self.out.warnings.contains(&s) {
            self.out.warnings.push(s);
        }
    }

    fn stmt(&mut self, s: impl Into<String>) {
        self.out.statements.push(s.into());
    }

    fn bad_name(&mut self, c: &SettingChange) {
        self.push(format!(
            "«{}» no es un nombre de parámetro válido: quedó afuera.",
            c.name
        ));
    }

    fn bad_scope(&mut self, c: &SettingChange) {
        self.push(format!(
            "«{}»: alcance «{}» desconocido: quedó afuera.",
            c.name, c.scope
        ));
    }

    fn no_default(&mut self, c: &SettingChange, engine: &str) {
        self.push(format!(
            "«{}»: {engine} no tiene un comando para volver al valor por omisión: quedó afuera (asignale el valor a mano).",
            c.name
        ));
    }

    fn no_database(&mut self, c: &SettingChange) {
        self.push(format!(
            "«{}» es de la base y no se indicó cuál: quedó afuera.",
            c.name
        ));
    }

    fn read_only(&mut self, c: &SettingChange) {
        self.push(format!("«{}» no se puede cambiar: quedó afuera.", c.name));
    }

    fn server_only(&mut self, c: &SettingChange) {
        self.push(format!(
            "«{}»: este motor no tiene configuración por base: quedó afuera.",
            c.name
        ));
    }

    fn restart_if(&mut self, c: &SettingChange) {
        if c.restart == Some(true) && !self.restart.contains(&c.name) {
            self.restart.push(c.name.clone());
        }
    }

    /// The extensions the engine can't install by script.
    fn extensions_left(&mut self, ext: &[ExtensionChange], how: &str) {
        if ext.is_empty() {
            return;
        }
        let names: Vec<&str> = ext.iter().map(|e| e.name.as_str()).collect();
        self.push(format!("{how}: quedaron afuera {}.", names.join(", ")));
    }

    fn finish(self) {
        if !self.restart.is_empty() {
            let s = format!(
                "Necesitan reiniciar el servidor para tomar efecto: {}.",
                self.restart.join(", ")
            );
            self.out.warnings.push(s);
        }
    }
}

/// Server-scope settings of `changes` and the rest warned as left out
/// (engines without database settings).
fn server_changes<'c>(changes: &'c SettingsChanges, w: &mut Warn) -> Vec<&'c SettingChange> {
    let mut v = Vec::new();
    for c in &changes.settings {
        match c.scope.as_str() {
            SCOPE_SERVER => v.push(c),
            SCOPE_DATABASE => w.server_only(c),
            _ => w.bad_scope(c),
        }
    }
    v
}

#[cfg(test)]
pub(crate) mod testing {
    //! Canned replies for the readers' unit tests.
    use super::*;

    /// Replies by the first statement fragment that matches; anything else
    /// fails as the server would ("no such view").
    #[derive(Default)]
    pub struct Canned {
        pub replies: Vec<(&'static str, Set)>,
        pub calls: Vec<(&'static str, Set, Vec<Option<String>>)>,
        pub seen: Vec<String>,
    }

    impl Source for Canned {
        fn query(&mut self, sql: &str, _params: &[&str]) -> Result<Set> {
            self.seen.push(sql.to_string());
            self.replies
                .iter()
                .find(|(k, _)| sql.contains(k))
                .map(|(_, s)| s.clone())
                .ok_or_else(|| Error::Query(format!("no existe: {sql}")))
        }

        fn call(
            &mut self,
            sql: &str,
            _ins: &[Option<&str>],
            _outs: usize,
        ) -> Result<(Set, Vec<Option<String>>)> {
            self.seen.push(sql.to_string());
            self.calls
                .iter()
                .find(|(k, _, _)| sql.contains(k))
                .map(|(_, s, o)| (s.clone(), o.clone()))
                .ok_or_else(|| Error::Query(format!("no existe: {sql}")))
        }
    }

    pub fn set(cols: &[&str], rows: Vec<Vec<Option<&str>>>) -> Set {
        Set::new(cols, rows)
    }

    pub fn change(
        scope: &str,
        name: &str,
        value: Option<&str>,
        restart: Option<bool>,
    ) -> SettingChange {
        SettingChange {
            scope: scope.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart,
        }
    }

    pub fn ext(name: &str, version: Option<&str>, action: &str, kind: &str) -> ExtensionChange {
        ExtensionChange {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            kind: kind.into(),
            version: version.map(str::to_string),
            action: action.into(),
        }
    }

    pub fn find<'a>(s: &'a ServerSettings, scope: &str, name: &str) -> &'a Setting {
        s.settings
            .iter()
            .find(|x| x.scope == scope && x.name == name)
            .unwrap_or_else(|| panic!("{scope} {name} missing in {:?}", s.settings))
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::presets::PRESETS;

    fn preset(id: &str) -> &'static Preset {
        PRESETS.iter().find(|p| p.id == id).unwrap()
    }

    #[test]
    fn every_preset_says_whether_it_can() {
        for p in PRESETS.iter() {
            if !supported(p) {
                assert!(unsupported_reason(p).is_some(), "{}", p.id);
                assert!(!scripts(p), "{}", p.id);
            }
        }
        assert!(supported(preset("db2")) && scripts(preset("db2")));
        assert!(supported(preset("db2zos")) && !scripts(preset("db2zos")));
        assert!(!supported(preset("odbc")));
        assert!(!supported(preset("access")));
        assert!(supported(preset("gbase8s")) && supported(preset("kyuubi")));
    }

    #[test]
    fn kinds_from_text() {
        assert_eq!(kind_of("ON").as_deref(), Some("bool"));
        assert_eq!(kind_of("-1").as_deref(), Some("integer"));
        assert_eq!(kind_of("1.000000e+02").as_deref(), Some("real"));
        assert_eq!(kind_of("SERVER").as_deref(), Some("string"));
        assert_eq!(kind_of(" ").as_deref(), None);
    }

    #[test]
    fn literals_and_names() {
        assert_eq!(num_or_lit("120"), "120");
        assert_eq!(num_or_lit("1.5"), "1.5");
        assert_eq!(num_or_lit("NaN"), "'NaN'");
        assert_eq!(num_or_lit("it's"), "'it''s'");
        assert!(plain("QUERY_TIMEOUT", &[]));
        assert!(!plain("x; DROP", &[]));
        assert!(plain("hive.exec.parallel", &['.']));
    }

    #[test]
    fn lost_connection_is_an_error_a_refusal_a_note() {
        struct Gone;
        impl Source for Gone {
            fn query(&mut self, _: &str, _: &[&str]) -> Result<Set> {
                Err(Error::Connect("se cortó".into()))
            }
            fn call(
                &mut self,
                _: &str,
                _: &[Option<&str>],
                _: usize,
            ) -> Result<(Set, Vec<Option<String>>)> {
                Err(Error::Connect("se cortó".into()))
            }
        }
        let mut g = Gone;
        let mut r = Reader::new(&mut g);
        assert!(r.q("x", "SELECT 1", &[]).is_err());
        let mut c = Canned::default();
        let mut r = Reader::new(&mut c);
        assert!(r.q("la vista X", "SELECT 1", &[]).unwrap().is_none());
        assert!(r.out.notes[0].starts_with("No se pudo leer la vista X"));
    }

    #[test]
    fn unsupported_presets_refuse() {
        let mut c = Canned::default();
        let ctx = Ctx {
            version: "1".into(),
        };
        assert!(matches!(
            read(preset("odbc"), &mut c, &ctx, None),
            Err(Error::Unsupported(_))
        ));
        assert!(script(preset("monetdb"), &SettingsChanges::default()).is_err());
        assert!(script(preset("exasol"), &SettingsChanges::default()).is_ok());
    }

    #[test]
    fn version_falls_back_to_the_driver() {
        let mut c = Canned::default();
        let ctx = Ctx {
            version: "05.00.0000".into(),
        };
        let got = read(preset("openedge"), &mut c, &ctx, None).unwrap();
        assert_eq!(got.version, "05.00.0000");
        assert!(!got.notes.is_empty());
    }
}
