//! The command line's connections: the saved ones, by id or by name as the
//! explorer shows them, with their saved passwords. DBine Enterprise
//! connections are refused: their sign-in needs DBine's window.

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::state::SavedConnection;
use dbine_core::StateStore;

/// How many saved names a "not found" lists.
const LISTED: usize = 20;

/// Text that looks like a connection string (a URL, `Server=…;Password=…`,
/// `host=… password=…`) rather than a saved connection's name or id.
pub(crate) fn looks_like_connection_string(text: &str) -> bool {
    text.contains("://") || text.contains('=') || text.contains(';')
}

pub(crate) fn enterprise_refused(name: &str) -> CommandError {
    CommandError::BadRequest(format!(
        "«{name}» es una conexión de DBine Enterprise: la línea de comandos todavía no las usa, porque su inicio de sesión necesita la ventana de DBine"
    ))
}

fn managed(store: &StateStore, c: &SavedConnection) -> CommandResult<bool> {
    Ok(store.is_managed_connection(&c.id)? || crate::enterprise::is_managed(&c.config))
}

/// A usable saved connection: `text` is its id, its exact name, or its name
/// in any case (when only one has it). A temporary connection (a file opened
/// for one run of the app) is not addressable.
pub(crate) fn resolve(store: &StateStore, text: &str) -> CommandResult<SavedConnection> {
    if let Some(c) = store.get_connection(text)? {
        if managed(store, &c)? {
            return Err(enterprise_refused(&c.name));
        }
        if !store.is_temporary_connection(&c.id)? {
            return Ok(c);
        }
    }
    let saved = store.list_connections()?;
    let lower = text.to_lowercase();
    let exact: Vec<&SavedConnection> = saved.iter().filter(|c| c.name == text).collect();
    let found = if exact.is_empty() {
        saved
            .iter()
            .filter(|c| c.name.to_lowercase() == lower)
            .collect()
    } else {
        exact
    };
    match found.as_slice() {
        [one] => {
            if managed(store, one)? {
                return Err(enterprise_refused(&one.name));
            }
            return Ok((*one).clone());
        }
        [] => {}
        many => {
            let ids: Vec<&str> = many.iter().map(|c| c.id.as_str()).collect();
            return Err(CommandError::BadRequest(format!(
                "hay {} conexiones con ese nombre: usá su id ({})",
                many.len(),
                ids.join(", ")
            )));
        }
    }
    // Not in the saved list: a DBine Enterprise one says so, by any case.
    if let Some(m) = store
        .list_managed_connections()?
        .iter()
        .find(|c| c.name == text || c.name.to_lowercase() == lower)
    {
        return Err(enterprise_refused(&m.name));
    }
    // What was typed is never repeated: it may be a connection string with
    // its password.
    if looks_like_connection_string(text) {
        return Err(CommandError::NotFound(
            "no existe esa conexión: se usa el nombre o el id de una conexión guardada, no una cadena de conexión".into(),
        ));
    }
    if saved.is_empty() {
        return Err(CommandError::NotFound(
            "no existe esa conexión: DBine no tiene conexiones guardadas".into(),
        ));
    }
    let mut names: Vec<&str> = saved.iter().take(LISTED).map(|c| c.name.as_str()).collect();
    if saved.len() > LISTED {
        names.push("…");
    }
    Err(CommandError::NotFound(format!(
        "no existe esa conexión. Conexiones guardadas: {}",
        names.join(", ")
    )))
}

/// Every keychain item these connections' connects read (their saved
/// passwords and other secrets, their SSH profiles'), read now with a time
/// limit: a keychain prompt nobody answers fails the command instead of
/// hanging it.
pub(crate) async fn ready(state: &AppState, ids: &[String]) -> CommandResult<()> {
    crate::tasks::headless::read_keychain_items(state, ids)
        .await
        .map_err(CommandError::AuthFailed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::ConnectionConfig;

    fn conn(id: &str, name: &str) -> SavedConnection {
        SavedConnection {
            id: id.into(),
            name: name.into(),
            color: None,
            config: ConnectionConfig {
                driver: "sqlite".into(),
                host: "/nowhere.sqlite".into(),
                ..Default::default()
            },
            save_password: false,
            folder_id: None,
            tags: Vec::new(),
            mcp_level: None,
            updated_at: String::new(),
        }
    }

    fn store(conns: &[(&str, &str)]) -> StateStore {
        let s = StateStore::open_in_memory().unwrap();
        for (id, name) in conns {
            s.save_connection(&conn(id, name)).unwrap();
        }
        s
    }

    fn err(store: &StateStore, text: &str) -> String {
        resolve(store, text).unwrap_err().to_string()
    }

    #[test]
    fn by_id_then_exact_name_then_any_case() {
        let s = store(&[("c1", "Ventas"), ("c2", "ventas EU")]);
        for text in ["c1", "Ventas", "VENTAS"] {
            assert_eq!(resolve(&s, text).unwrap().id, "c1", "{text}");
        }
        assert_eq!(resolve(&s, "Ventas EU").unwrap().id, "c2");
        // An exact name wins over another one's case-insensitive match.
        let s = store(&[("c1", "Prod"), ("c2", "PROD")]);
        assert_eq!(resolve(&s, "PROD").unwrap().id, "c2");
        assert!(err(&s, "prod").contains("c1"));
    }

    #[test]
    fn ambiguous_names_list_the_ids() {
        let s = store(&[("id-uno", "Prod"), ("id-dos", "Prod")]);
        let e = err(&s, "Prod");
        assert!(e.contains("id-uno") && e.contains("id-dos"), "{e}");
    }

    #[test]
    fn unknown_lists_saved_names() {
        let s = store(&[("c1", "Ventas"), ("c2", "Compras")]);
        let e = err(&s, "nada");
        assert!(
            e.contains("no existe") && e.contains("Ventas") && e.contains("Compras"),
            "{e}"
        );
        let many: Vec<(String, String)> = (0..25)
            .map(|i| (format!("c{i}"), format!("base {i:02}")))
            .collect();
        let refs: Vec<(&str, &str)> = many.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let e = err(&store(&refs), "nada");
        assert!(
            e.contains("base 19") && !e.contains("base 20") && e.ends_with('…'),
            "{e}"
        );
        assert!(err(&store(&[]), "nada").contains("no tiene conexiones"));
        // A connection string isn't repeated, in any of its forms.
        for text in [
            "postgres://ana:hunter2@db/x",
            "Server=db;User Id=sa;Password=hunter2",
            "host=db password=hunter2",
            "Data Source=db;Pwd=hunter2",
        ] {
            let e = err(&s, text);
            assert!(
                !e.contains("hunter2") && e.contains("cadena de conexión"),
                "{text}: {e}"
            );
        }
        // Nor anything else that was typed.
        assert!(!err(&s, "nada").contains("nada"));
    }

    #[test]
    fn enterprise_connections_are_refused_by_id_and_name() {
        let s = store(&[("c1", "Ventas")]);
        s.set_managed_connections(&[conn("ent-p1", "Ventas prod")])
            .unwrap();
        for text in ["ent-p1", "ventas PROD", "Ventas prod"] {
            let e = err(&s, text);
            assert!(e.contains("DBine Enterprise"), "{text}: {e}");
            assert!(!e.contains("no existe"), "{text}: {e}");
        }
        // A saved one whose config is the company's, too.
        let mut c = conn("c9", "Empresa");
        c.config
            .options
            .insert(crate::enterprise::PROFILE_OPTION.into(), "p".into());
        s.save_connection(&c).unwrap();
        assert!(err(&s, "Empresa").contains("DBine Enterprise"));
        assert!(err(&s, "c9").contains("DBine Enterprise"));
    }

    /// The keychain items the command line reads first, with its time
    /// limit: the ones a connect would read.
    #[test]
    fn keychain_items_are_the_connects() {
        let s = store(&[("c1", "Ventas")]);
        let state = AppState::new(s);
        assert!(state.keychain_items("c1").unwrap().is_empty(), "no secret");
        let mut c = conn("c2", "Con contraseña");
        c.save_password = true;
        state.store.save_connection(&c).unwrap();
        assert_eq!(
            state.keychain_items("c2").unwrap(),
            [("c2".to_string(), true)]
        );
        // A tunnel's secrets live there too, without the password.
        let mut c = conn("c3", "Por SSH");
        c.config.options.insert("ssh.enabled".into(), "true".into());
        state.store.save_connection(&c).unwrap();
        assert_eq!(
            state.keychain_items("c3").unwrap(),
            [("c3".to_string(), false)]
        );
        assert!(state.keychain_items("nada").unwrap().is_empty());
    }

    #[test]
    fn temporary_connections_are_not_addressable() {
        let s = store(&[("c1", "Ventas")]);
        s.add_temporary_connection(&conn("t1", "archivo.sqlite"))
            .unwrap();
        assert!(err(&s, "t1").contains("no existe"));
        assert!(err(&s, "archivo.sqlite").contains("no existe"));
    }
}
