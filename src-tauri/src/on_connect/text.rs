//! The setup's text, read and written without a session: the shared rules
//! of `dbine-session-setup` (the same ones DBine Enterprise's Bastion runs
//! a managed connection's setup with), bound to the app's driver.

use dbine_driver::params::ParamValue;
use dbine_driver::sql::ScriptDialect;
use dbine_driver::Driver;

pub use dbine_session_setup::{
    failure, placeholders, placeholders_lenient, shown, used_names, valid_name, Placeholder, Unit,
    MAX_TEXT,
};

/// The dialect the setup is read with: the driver's, statement by statement.
pub fn dialect(driver: &dyn Driver) -> ScriptDialect {
    driver.script_dialect().statements()
}

/// How `driver` writes `v` as one string literal.
fn literal(driver: &dyn Driver, v: &str) -> Result<String, String> {
    driver
        .param_literal(&ParamValue::Text(v.to_string()))
        .map_err(|e| e.to_string())
}

/// The statements of the setup, split as the engine reads it.
pub fn units(driver: &dyn Driver, text: &str) -> Result<Vec<Unit>, String> {
    let stmts = if dbine_session_setup::splits_as_sql(driver.info().language) {
        dbine_session_setup::split_sql(text, &dialect(driver))
    } else {
        driver.split_script(text)
    };
    dbine_session_setup::units(stmts)
}

/// `unit` with its values written in, as `driver` writes a literal.
pub fn expand<'v>(
    driver: &dyn Driver,
    unit: &Unit,
    all: &[Placeholder],
    value: impl Fn(&str) -> Option<&'v str>,
) -> Result<String, String> {
    dbine_session_setup::expand(unit, all, value, |v| literal(driver, v))
}

/// `msg` with every value taken back out, as `${NAME}`.
pub fn redact(driver: &dyn Driver, msg: &str, values: &[(&str, &str)]) -> String {
    dbine_session_setup::redact(msg, values, |v| literal(driver, v).ok())
}

/// A statement that chooses where the session lands.
pub fn is_landing(driver: &dyn Driver, unit: &str) -> bool {
    dbine_session_setup::is_landing(driver.info().language, &dialect(driver), unit)
}

/// On a read-only connection, why a statement of the setup can't run.
pub fn read_only_refusal(driver: &dyn Driver, unit: &str) -> Option<String> {
    dbine_session_setup::read_only_refusal(driver.info().id, &dialect(driver), unit)
}

#[cfg(test)]
#[path = "text_tests.rs"]
mod tests;
