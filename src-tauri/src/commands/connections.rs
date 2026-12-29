use crate::error::{CommandError, CommandResult};
use crate::on_connect;
use crate::state::{apply_secrets, driver_info, extract_secrets, meta_key, AppState};
use dbine_core::secret_sources as source_defs;
use dbine_core::secrets;
use dbine_core::ssh_profiles;
use dbine_core::SavedConnection;
use dbine_driver::{ConnectionConfig, DriverInfo};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tauri::State;

/// A driver as the UI sees it: its info plus the query-syntax help.
#[derive(Serialize)]
pub struct DriverDescriptor {
    #[serde(flatten)]
    info: DriverInfo,
    query_help: &'static str,
    supports_explain: bool,
    /// "Comparar esquemas" can apply changes to it.
    supports_schema_sync: bool,
    /// The kinds "Comparar esquemas" applies changes to, when they differ
    /// by kind (`dbine_driver::schema_sync_kinds`); `None`:
    /// `supports_schema_sync` for every kind.
    schema_sync_kinds: Option<Vec<String>>,
    supports_profiler: bool,
    /// A table's indexes with their usage (`Session::index_usage`).
    supports_index_usage: bool,
    /// The value viewer reads a cut value whole by its row's key
    /// (`Session::cell_value`).
    supports_cell_value: bool,
    /// Change scripts write a whole `0x…` into a binary column as bytes
    /// (`Driver::writes_binary_hex`): "Cargar desde archivo…" on binary.
    writes_binary_hex: bool,
    /// Queries read other databases as `db.table` (`Driver::cross_database`).
    cross_database: bool,
    /// "Ver dependencias…" (`Session::dependents`).
    supports_dependencies: bool,
    /// "Deshabilitar / Habilitar índice" (`Driver::index_toggle_script`).
    supports_index_toggle: bool,
    /// The plan's "Actualizar estadísticas…"
    /// (`Driver::refresh_statistics_script`).
    supports_refresh_statistics: bool,
    /// "Renombrar…" (`Driver::rename_spec`); `None`: not offered.
    rename: Option<dbine_driver::RenameSpec>,
    /// "Asignar login…" in Users and permissions (`Driver::supports_map_login`).
    supports_map_login: bool,
    /// Databases of keys, searched on the server (Redis, etcd).
    key_search: Option<dbine_driver::KeySearch>,
    capabilities: dbine_driver::Capabilities,
    designer: Option<dbine_driver::DesignerSpec>,
    create_templates: Vec<dbine_driver::CreateTemplate>,
    /// Users and permissions (docs/users-and-permissions.md).
    security: Option<dbine_driver::SecuritySpec>,
    /// The engine's own backups (docs/backups.md).
    backup: Option<dbine_driver::BackupSpec>,
    /// "Nuevo esquema…" / "Borrar esquema…"; `None`: not offered.
    schema_spec: Option<dbine_driver::SchemaSpec>,
    /// "Nueva base de datos"'s advanced options; empty: just the name.
    create_database_fields: Vec<dbine_driver::Field>,
    script_separator: &'static str,
    /// How the editor runs a script ("Seguir si hay un error" only matters
    /// when it isn't `whole`) and the engine's defaults for it.
    script_mode: dbine_driver::ScriptMode,
    script_defaults: dbine_driver::ScriptDefaults,
    /// The editor offers the Auto/Manual transactions toggle.
    supports_manual_transactions: bool,
    /// The engine keys each row by its vector (Ahnlich), so a vector primary
    /// key finds the row by its exact float32 numbers: the grid edits and
    /// deletes by it (`dbine_schema`'s `Dialect::vector_is_key`).
    vector_is_key: bool,
    /// The vector search ("Buscar similares" and the search panel); absent:
    /// not offered (`Driver::vector_search_spec`).
    vector_search: Option<dbine_driver::VectorSearchSpec>,
    /// Which objects only take new rows (`Driver::append_only`): the
    /// import doesn't offer update / upsert there.
    append_only: dbine_driver::AppendOnly,
    /// The "On connect" section's templates (crate::on_connect::templates);
    /// absent: the engine keeps no session, so it has no setup.
    on_connect: Option<Vec<crate::on_connect::templates::TemplateInfo>>,
}

#[tauri::command]
pub async fn list_drivers() -> CommandResult<Vec<DriverDescriptor>> {
    Ok(dbine_drivers::all()
        .iter()
        .map(|d| DriverDescriptor {
            info: d.info().clone(),
            query_help: d.query_help(),
            supports_explain: d.supports_explain(),
            supports_schema_sync: d.supports_schema_sync(),
            schema_sync_kinds: dbine_driver::schema_sync_kinds(d.as_ref()),
            supports_profiler: d.supports_profiler(),
            supports_index_usage: d.supports_index_usage(),
            supports_cell_value: d.supports_cell_value(),
            writes_binary_hex: d.writes_binary_hex(),
            cross_database: d.cross_database(),
            supports_dependencies: d.supports_dependencies(),
            supports_index_toggle: d.supports_index_toggle(),
            supports_refresh_statistics: d.supports_refresh_statistics(),
            rename: d.rename_spec(),
            supports_map_login: d.supports_map_login(),
            key_search: d.key_search(),
            capabilities: d.capabilities(),
            designer: d.designer(),
            create_templates: d.create_templates(),
            security: d.security(),
            backup: d.backup(),
            schema_spec: d.schema_spec(),
            create_database_fields: d.create_database_fields(),
            script_separator: d.script_separator(),
            script_mode: d.script_mode(),
            script_defaults: d.script_defaults(),
            supports_manual_transactions: d.supports_manual_transactions(),
            vector_is_key: dbine_schema::dialect::for_driver(d.info().id)
                .is_some_and(|x| x.vector_is_key()),
            vector_search: d.vector_search_spec(),
            append_only: d.append_only(),
            on_connect: crate::on_connect::supported(d.info().id)
                .then(|| crate::on_connect::templates::for_driver(d.info())),
        })
        .collect())
}

/// A connection as the explorer lists it.
#[derive(Serialize)]
pub struct ListedConnection {
    #[serde(flatten)]
    pub connection: SavedConnection,
    /// A file opened from the OS, not saved (src/open_files.rs).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub temporary: bool,
    /// One of the company's, from DBine Enterprise (src/enterprise).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub managed: bool,
}

/// The tags that mark a production connection (`dbine_core::production`):
/// the UI marks its query tabs and asks before changes with the same set.
#[tauri::command]
pub fn production_tags() -> Vec<&'static str> {
    dbine_core::production::PRODUCTION_TAGS.to_vec()
}

/// The saved connections, after the files opened in this run (temporary).
#[tauri::command]
pub async fn list_connections(state: State<'_, AppState>) -> CommandResult<Vec<ListedConnection>> {
    let temporary = state
        .store
        .list_temporary_connections()?
        .into_iter()
        .map(|connection| ListedConnection {
            connection,
            temporary: true,
            managed: false,
        });
    let saved = state
        .store
        .list_connections()?
        .into_iter()
        .map(|connection| ListedConnection {
            connection,
            temporary: false,
            managed: false,
        });
    let managed = state
        .store
        .list_managed_connections()?
        .into_iter()
        .map(|connection| ListedConnection {
            connection,
            temporary: false,
            managed: true,
        });
    Ok(temporary.chain(saved).chain(managed).collect())
}

#[derive(Deserialize)]
pub struct SaveConnectionArgs {
    /// Secret fields may come filled in: they're moved to the keychain.
    /// A secret left empty keeps the stored value.
    pub connection: SavedConnection,
    /// The connection a new form was copied from ("Duplicar conexión"):
    /// while its definition for a field is unconfirmed, the copy's isn't
    /// confirmed by saving it either.
    #[serde(default)]
    pub duplicate_of: Option<String>,
    /// The user forgot the pinned certificate in the form ("Olvidar"). Without
    /// it, a config with no `tls_pin` keeps the stored one: a form opened
    /// before the first connect never saw the pin saved meanwhile.
    #[serde(default)]
    pub forget_tls_pin: bool,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn save_connection(
    state: State<'_, AppState>,
    args: SaveConnectionArgs,
) -> CommandResult<SavedConnection> {
    let mut conn = args.connection;
    if conn.id.is_empty() {
        conn.id = uuid::Uuid::new_v4().to_string();
    }
    crate::enterprise::refuse_if_managed(&state.store, &conn.id)?;
    // Only DBine Enterprise makes connections that go through its gateway.
    if crate::enterprise::is_managed(&conn.config) {
        return Err(CommandError::BadRequest(
            "las conexiones de DBine Enterprise las administra la empresa: no se cambian desde acá"
                .into(),
        ));
    }
    if conn.name.trim().is_empty() {
        return Err(CommandError::BadRequest(
            "la conexión necesita un nombre".into(),
        ));
    }
    crate::mcp::check_override(conn.mcp_level.as_deref())?;
    // Values typed for the "On connect" variables: never in the config.
    let mut typed_vars = on_connect::take_typed(&mut conn.config);
    let info = driver_info(&conn.config.driver)?;
    // The "On connect" setup: read in the engine's language, its variables
    // only those the text uses.
    let setup = match on_connect::read(&conn.config) {
        None => {
            conn.config.options.remove(on_connect::TEXT);
            conn.config.options.remove(on_connect::VARS);
            None
        }
        Some(Err(e)) => return Err(CommandError::BadRequest(e)),
        Some(Ok(mut def)) => {
            let driver = dbine_drivers::find(info.id)
                .ok_or_else(|| CommandError::BadRequest(format!("no hay driver '{}'", info.id)))?;
            let used = on_connect::commands::validate(driver.as_ref(), &def.text)
                .map_err(CommandError::BadRequest)?;
            def.vars.retain(|k, _| used.contains(k));
            on_connect::write(&mut conn.config, &def);
            Some((def, used))
        }
    };
    // A tunnel through an SSH profile: the profile has the SSH settings and
    // secrets, the connection only names it (and keeps its own server).
    let uses_profile = match ssh_profiles::profile_of(&conn.config) {
        Some(pid) => {
            if state.store.get_ssh_profile(pid)?.is_none() {
                return Err(CommandError::BadRequest(
                    "el perfil SSH elegido ya no existe".into(),
                ));
            }
            ssh_profiles::detach(&mut conn.config);
            true
        }
        None => {
            conn.config.options.remove(ssh_profiles::PROFILE);
            false
        }
    };
    // Where secret fields come from (docs/secret-sources.md): only fields
    // that are secret here, each definition complete.
    let mut sources =
        source_defs::read(&conn.config).map_err(|e| CommandError::BadRequest(e.to_string()))?;
    sources.retain(|k, _| {
        info.fields.iter().any(|f| f.secret && f.key == k)
            || crate::tunnels::SECRETS.contains(&k.as_str())
            || on_connect::variable_of(k).is_some_and(|n| {
                setup
                    .as_ref()
                    .is_some_and(|(d, _)| d.vars.get(n) == Some(&on_connect::VarSource::Source))
            })
    });
    for (field, src) in &sources {
        src.validate().map_err(|e| {
            CommandError::BadRequest(format!(
                "el origen de «{}» no es válido: {e}",
                crate::secret_sources::field_label(Some(info), field)
            ))
        })?;
    }
    source_defs::write(&mut conn.config, &sources);
    let typed = extract_secrets(&mut conn.config, info);
    // What the keychain keeps: the driver's secret fields (the password
    // only with `save_password`), the SSH tunnel's (there's no prompt for
    // them) and the Vault tokens of fields that use Vault. Never a field
    // whose value comes from a source.
    let keep = |k: &str| {
        if sources.contains_key(k) {
            return false;
        }
        if let Some((field, slot)) = source_defs::token_parts(k) {
            return sources
                .get(field)
                .is_some_and(|s| s.token_slots().contains(&slot));
        }
        (crate::tunnels::SECRETS.contains(&k) && !uses_profile)
            || info
                .fields
                .iter()
                .any(|f| f.secret && f.key == k && (k != "password" || conn.save_password))
    };
    let typed: secrets::Secrets = typed.into_iter().filter(|(k, _)| keep(k)).collect();
    let has_vault = sources.values().any(|s| !s.token_slots().is_empty());
    // The keychain is only touched when there's something to keep.
    if conn.save_password
        || !typed.is_empty()
        || crate::tunnels::enabled(&conn.config)
        || has_vault
        || info.fields.iter().any(|f| f.secret && f.key != "password")
    {
        let mut stored = secrets::get(&conn.id).unwrap_or_default();
        // Drops what the driver no longer has (driver changed) too.
        stored.retain(|k, _| keep(k));
        stored.extend(typed);
        secrets::set(&conn.id, &stored)?;
    } else {
        secrets::delete(&conn.id)?;
    }
    // The setup's variables typed in the form: in a keychain item of their
    // own (the cloud backup carries only the connection's), only those read
    // from the keychain; one left empty keeps the stored value.
    save_on_connect_values(
        &conn.id,
        setup.as_ref().map(|(d, used)| (d, used.as_slice())),
        &mut typed_vars,
    )?;
    state
        .keychain_cache
        .remove(&on_connect::keychain_id(&conn.id));
    on_connect::forget_run(&conn.id);
    // Typed in this form on this computer: confirmed. A definition that
    // came from outside (an import, a restored backup) and was left as it
    // was, or copied, isn't, and neither is anything saved over a field
    // whose stored definition is still unconfirmed: it's confirmed when it
    // first runs.
    let saved = state.store.list_connections()?;
    confirm_typed(&saved, &conn.id, args.duplicate_of.as_deref(), &sources)?;
    if let Some((def, _)) = &setup {
        if !on_connect::is_confirmed(&conn.id, def)
            && !on_connect::needs_confirmation(
                &saved,
                Some(&conn.id),
                args.duplicate_of.as_deref(),
                def,
            )
        {
            source_defs::approve(&on_connect::digest(&conn.id, def))?;
        }
    }
    // An opened file saved as it is ("Guardar conexión") keeps its sessions.
    let mut keep_sessions = false;
    // Pointed at another server, database or login: its cached tree is
    // someone else's.
    if let Some(old) = state.store.get_connection(&conn.id)? {
        keep_sessions = state.store.is_temporary_connection(&conn.id)?
            && serde_json::to_value(&old.config).ok() == serde_json::to_value(&conn.config).ok();
        if !args.forget_tls_pin {
            keep_stored_pin(&old.config, &mut conn.config);
        }
        forget_pin_of_another_server(&old.config, &mut conn.config);
        let (a, b) = (&old.config, &conn.config);
        if a.driver != b.driver
            || a.host != b.host
            || a.port != b.port
            || a.database != b.database
            || a.username != b.username
            || a.options != b.options
        {
            state.cache_forget(&conn.id);
        }
    }
    // Settings changed: open sessions would keep using the old ones.
    if !keep_sessions {
        state.close_connection_sessions(&conn.id);
    }
    state.typed_secrets.remove(&conn.id);
    state.keychain_cache.remove(&conn.id);
    Ok(state.store.save_connection(&conn)?)
}

/// A config saved without a pin keeps the stored one (the app saved it
/// after the form was opened); [`forget_pin_of_another_server`] then drops
/// it if the form points at another server.
fn keep_stored_pin(old: &ConnectionConfig, new: &mut ConnectionConfig) {
    if new.option(dbine_driver::TLS_PIN).is_none() {
        if let Some(pin) = old.option(dbine_driver::TLS_PIN) {
            new.options
                .insert(dbine_driver::TLS_PIN.to_string(), pin.to_string());
        }
    }
}

/// The certificate pinned for one server (`dbine_driver::TLS_PIN`) isn't
/// carried to another: a form pointed at another host, port or engine
/// pins the new server's certificate on its first connect.
fn forget_pin_of_another_server(old: &ConnectionConfig, new: &mut ConnectionConfig) {
    let moved =
        old.driver != new.driver || old.host.trim() != new.host.trim() || old.port != new.port;
    if moved && new.option(dbine_driver::TLS_PIN) == old.option(dbine_driver::TLS_PIN) {
        new.options.remove(dbine_driver::TLS_PIN);
    }
}

/// Keep the "On connect" variables' typed values (`typed`, wiped after) in
/// the connection's item for them: only the variables the text uses and
/// reads from the keychain. An empty value keeps the stored one; no such
/// variable left, the item goes.
fn save_on_connect_values(
    id: &str,
    setup: Option<(&on_connect::Definition, &[String])>,
    typed: &mut BTreeMap<String, String>,
) -> CommandResult<()> {
    let kid = on_connect::keychain_id(id);
    let kept: Vec<&String> = setup
        .map(|(d, used)| {
            used.iter()
                .filter(|n| matches!(d.vars.get(*n), None | Some(on_connect::VarSource::Keychain)))
                .collect()
        })
        .unwrap_or_default();
    let mut stored = if kept.is_empty() {
        secrets::Secrets::new()
    } else {
        secrets::get(&kid).unwrap_or_default()
    };
    stored.retain(|k, _| kept.contains(&k));
    for (k, v) in typed.iter_mut() {
        if kept.contains(&k) && !v.is_empty() {
            stored.insert(k.clone(), std::mem::take(v));
        }
        source_defs::wipe(v);
    }
    let r = if stored.is_empty() {
        secrets::delete(&kid)
    } else {
        secrets::set(&kid, &stored)
    };
    for v in stored.values_mut() {
        source_defs::wipe(v);
    }
    Ok(r?)
}

/// Confirm the definitions saved for connection `id` that were typed in its
/// form here (`saved` is the state before the save; `duplicate_of`, the
/// connection the form was copied from).
fn confirm_typed(
    saved: &[SavedConnection],
    id: &str,
    duplicate_of: Option<&str>,
    sources: &source_defs::SecretSources,
) -> CommandResult<()> {
    for (field, src) in sources {
        let digest = source_defs::digest(id, field, src);
        if !source_defs::is_approved(&digest)
            && !source_defs::needs_confirmation(saved, Some(id), duplicate_of, field, src)
        {
            source_defs::approve(&digest)?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct TrustSshHostArgs {
    pub connection_id: String,
    /// The key bound to the server it was accepted for, `[host]:port SHA256:…`,
    /// with the host, port and fingerprint the `ssh_unknown_host` error gave
    /// (web/src/composables/sshTrust.ts). A bare fingerprint is refused: it
    /// would say nothing about which server it is for.
    pub fingerprint: String,
}

/// Trust an SSH server's key for a saved connection's tunnel (the user
/// checked the fingerprint): it's added to `ssh.trusted`, for that server
/// only, which has to be one of the tunnel's and have no other key accepted
/// (a changed key is forgotten in the connection's form first, never
/// replaced from the first-connection prompt).
#[tauri::command(rename_all = "camelCase")]
pub async fn trust_ssh_host(
    state: State<'_, AppState>,
    args: TrustSshHostArgs,
) -> CommandResult<()> {
    let mut conn = state
        .store
        .get_connection(&args.connection_id)?
        .ok_or_else(|| {
            CommandError::NotFound(format!("no existe la conexión '{}'", args.connection_id))
        })?;
    // The keys are the SSH servers': with a profile, they're the profile's.
    if let Some(pid) = ssh_profiles::profile_of(&conn.config) {
        return crate::commands::ssh_profiles::trust_in_profile(
            &state.store,
            pid,
            &args.fingerprint,
        )
        .await;
    }
    crate::tunnels::trust(&mut conn.config, &args.fingerprint).await?;
    state.store.save_connection(&conn)?;
    Ok(())
}

#[derive(Deserialize)]
pub struct TrustTlsPinArgs {
    pub connection_id: String,
    /// The certificate the server presented (`presented_pin` of the
    /// TlsPinChanged failure the user saw), SHA-256 in any spelling.
    pub fingerprint: String,
}

/// "Confiar en el certificado nuevo": the connection pins the certificate
/// whose fingerprint the TlsPinChanged explanation named
/// (`dbine_driver::TLS_PIN`) and its sessions close. Only that certificate
/// is trusted: a server that presents another one next fails again. Only
/// from the user's click on that explanation.
#[tauri::command(rename_all = "camelCase")]
pub async fn trust_tls_pin(state: State<'_, AppState>, args: TrustTlsPinArgs) -> CommandResult<()> {
    crate::enterprise::refuse_if_managed(&state.store, &args.connection_id)?;
    store_trusted_pin(&state.store, &args.connection_id, &args.fingerprint)?;
    state.close_connection_sessions(&args.connection_id);
    Ok(())
}

fn store_trusted_pin(
    store: &dbine_core::StateStore,
    connection_id: &str,
    fingerprint: &str,
) -> CommandResult<()> {
    let Some(pin) = dbine_tls::normalize_pin(fingerprint) else {
        return Err(CommandError::BadRequest(
            "la huella del certificado no es un SHA-256".into(),
        ));
    };
    if store.get_connection(connection_id)?.is_none() {
        return Err(CommandError::NotFound(format!(
            "no existe la conexión '{connection_id}'"
        )));
    }
    store.set_connection_option(connection_id, dbine_driver::TLS_PIN, Some(&pin))?;
    Ok(())
}

#[derive(Deserialize)]
pub struct AllowLegacyTlsArgs {
    pub connection_id: String,
}

/// "Conectar con TLS antiguo": the user's yes to the question the app asks
/// when a server only answers with TLS 1.0/1.1 (a connect failure with
/// code `TLS_LEGACY_ONLY`). The connection keeps that yes (its legacy TLS
/// option, e.g. SQL Server's `LegacyTls`) and its sessions close; the next
/// connect goes to the host that negotiates it (`dbine_drivers::VARIANTS`).
/// Only from that click: a failed TLS 1.2 handshake never turns it on by
/// itself, and the connection form turns it off again.
#[tauri::command(rename_all = "camelCase")]
pub async fn allow_legacy_tls(
    state: State<'_, AppState>,
    args: AllowLegacyTlsArgs,
) -> CommandResult<()> {
    crate::enterprise::refuse_if_managed(&state.store, &args.connection_id)?;
    store_legacy_tls(&state.store, &args.connection_id, |driver| {
        let fields = dbine_drivers::find(driver).map(|d| d.info().fields.clone());
        dbine_drivers::VARIANTS
            .iter()
            .find(|v| {
                fields
                    .as_ref()
                    .is_some_and(|f| f.iter().any(|f| f.key == v.option))
            })
            .map(|v| v.option)
    })?;
    state.close_connection_sessions(&args.connection_id);
    Ok(())
}

/// Turns on the option `option_of` gives for the connection's driver.
fn store_legacy_tls(
    store: &dbine_core::StateStore,
    connection_id: &str,
    option_of: impl Fn(&str) -> Option<&'static str>,
) -> CommandResult<()> {
    let conn = store.get_connection(connection_id)?.ok_or_else(|| {
        CommandError::NotFound(format!("no existe la conexión '{connection_id}'"))
    })?;
    let Some(option) = option_of(&conn.config.driver) else {
        return Err(CommandError::BadRequest(
            "este motor no tiene la opción de TLS antiguo".into(),
        ));
    };
    store.set_connection_option(connection_id, option, Some("true"))?;
    Ok(())
}

#[derive(Deserialize)]
pub struct IdArgs {
    pub id: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn delete_connection(state: State<'_, AppState>, args: IdArgs) -> CommandResult<()> {
    crate::enterprise::refuse_if_managed(&state.store, &args.id)?;
    // Its confirmations go too.
    if let Some(old) = state.store.get_connection(&args.id)? {
        let digests: Vec<String> = source_defs::read(&old.config)
            .unwrap_or_default()
            .iter()
            .map(|(f, s)| source_defs::digest(&args.id, f, s))
            .chain(
                on_connect::read(&old.config)
                    .and_then(Result::ok)
                    .map(|d| on_connect::digest(&args.id, &d)),
            )
            .collect();
        let _ = source_defs::forget(&digests);
    }
    on_connect::forget_run(&args.id);
    state
        .keychain_cache
        .remove(&on_connect::keychain_id(&args.id));
    secrets::delete(&on_connect::keychain_id(&args.id))?;
    state.close_connection_sessions(&args.id);
    state.typed_secrets.remove(&args.id);
    state.keychain_cache.remove(&args.id);
    secrets::delete(&args.id)?;
    state.cache_forget(&args.id);
    super::top_statements::forget(&args.id);
    Ok(state.store.delete_connection(&args.id)?)
}

#[derive(Deserialize)]
pub struct TestConnectionArgs {
    pub config: ConnectionConfig,
    /// When editing a saved connection, secret fields left empty take the
    /// stored values.
    pub connection_id: Option<String>,
    /// The connection a new form was copied from ("Duplicar conexión").
    #[serde(default)]
    pub duplicate_of: Option<String>,
}

#[derive(Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
    /// Why it failed, when the backend could tell (the same `detail` a
    /// failed connect carries): the form's "Ver qué pasa…" explains it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl TestResult {
    /// A failed test: the error's own words, and the classification the app
    /// would give the same error on connect.
    fn failed_with(message: String, e: CommandError) -> Self {
        TestResult {
            ok: false,
            detail: e.detail().and_then(|d| serde_json::to_value(d).ok()),
            message,
        }
    }
}

/// Never fails: the outcome is in the result, for the dialog to show.
#[tauri::command(rename_all = "camelCase")]
pub async fn test_connection(
    state: State<'_, AppState>,
    args: TestConnectionArgs,
) -> CommandResult<TestResult> {
    // Vault database credentials the test asks for are revoked as soon as
    // its session is closed (not held like a saved connection's).
    crate::secret_sources::with_form_leases(test_connection_with(&state, args)).await
}

async fn test_connection_with(
    state: &AppState,
    args: TestConnectionArgs,
) -> CommandResult<TestResult> {
    let mut cfg = args.config;
    // Its tunnel's SSH profile, with its secrets and sources (resolved as
    // the profile's).
    let uses_profile = ssh_profiles::profile_of(&cfg).is_some();
    match state.form_with_profile(&mut cfg).await {
        Ok(()) => {}
        Err(e @ (CommandError::SecretSourceApproval(_) | CommandError::SecretSourceUnlock(_))) => {
            return Err(e)
        }
        Err(e) => return Ok(TestResult::failed_with(e.to_string(), e)),
    }
    // The form's sources (resolved below) and Vault tokens it typed.
    let sources = match source_defs::take(&mut cfg) {
        Ok(s) => s,
        Err(e) => return Ok(TestResult::failed_with(e.to_string(), e.into())),
    };
    let mut tokens = crate::secret_sources::take_tokens(&mut cfg);
    let id = args.connection_id.as_deref().filter(|i| !i.is_empty());
    let mut name = String::new();
    if let Some(id) = id {
        let mut known = secrets::get(id).unwrap_or_default();
        if let Some(t) = state.typed_secrets.get(id) {
            known.extend(t.clone());
        }
        for (k, v) in crate::secret_sources::tokens_of(&known) {
            tokens.entry(k).or_insert(v);
        }
        // Only fill what the form left empty, and nothing a source gives
        // (nor the tunnel's, when a profile gives them).
        known.retain(|k, _| !k.starts_with(source_defs::TOKEN_PREFIX) && !sources.contains_key(k));
        if uses_profile {
            known.retain(|k, _| !ssh_profiles::is_tunnel_secret(k));
        }
        known.retain(|k, _| {
            if k == "password" {
                cfg.password.as_deref().unwrap_or("").is_empty()
            } else {
                cfg.option(k).is_none()
            }
        });
        apply_secrets(&mut cfg, &known);
        name = state
            .store
            .get_connection(id)?
            .map(|c| c.name)
            .unwrap_or_default();
    }
    // A definition that came from outside asks first, and so does a master
    // password asked when needed (errors the UI answers); one that fails is
    // a failed test.
    match crate::secret_sources::fill(
        &state.store,
        &mut cfg,
        &sources,
        &tokens,
        crate::secret_sources::Origin::Form {
            id,
            duplicate_of: args.duplicate_of.as_deref().filter(|i| !i.is_empty()),
            name: &name,
        },
    )
    .await
    {
        Ok(()) => {}
        Err(e @ (CommandError::SecretSourceApproval(_) | CommandError::SecretSourceUnlock(_))) => {
            return Err(e)
        }
        Err(e) => return Ok(TestResult::failed_with(e.to_string(), e)),
    }
    // DuckDB without a repository of its own: the one in Settings, as
    // when the saved connection opens (AppState::connect_plan).
    crate::local_duckdb::inherit_settings_extension_repository(&state.store, &mut cfg);
    // The form's "On connect" setup runs in the test's session, as typed.
    let setup = match on_connect::prepare_form(
        state,
        &mut cfg,
        id,
        args.duplicate_of.as_deref().filter(|i| !i.is_empty()),
        &name,
        &sources,
        &tokens,
    )
    .await
    {
        Ok(s) => s,
        Err(
            e @ (CommandError::OnConnectApproval(_)
            | CommandError::OnConnectValues(_)
            | CommandError::SecretSourceApproval(_)
            | CommandError::SecretSourceUnlock(_)),
        ) => return Err(e),
        Err(e) => return Ok(TestResult::failed_with(e.to_string(), e)),
    };
    // The tunnel lives until the test ends. An unknown SSH server is an
    // error (the UI asks to trust it), not a failed test.
    let tunnel = match state.tunnels.route(None, &mut cfg).await {
        Ok(t) => t,
        Err(e @ CommandError::SshUnknownHost { .. }) => return Err(e),
        Err(e) => return Ok(TestResult::failed_with(e.to_string(), e)),
    };
    // A cloud sign-in (AWS IAM, Google Cloud IAM, Entra ID): the result
    // says who signed in. Only here: never in the explorer, the feedback
    // report or the documentation, which also show the version.
    if matches!(
        cfg.option("auth"),
        Some("aws_iam" | "gcp_iam" | "azure_entra")
    ) {
        cfg.options
            .insert("describe_identity".into(), "true".into());
    }
    let run = async {
        let mut s = on_connect::open(&cfg, None, setup.as_ref()).await?;
        Ok::<_, CommandError>(s.server_version().await?)
    };
    let result = run.await;
    drop(tunnel);
    Ok(match result {
        Ok(v) => TestResult {
            ok: true,
            message: v,
            detail: None,
        },
        Err(e) => TestResult::failed_with(e.to_string(), e),
    })
}

#[derive(Deserialize)]
pub struct ConnectArgs {
    pub connection_id: String,
    /// Typed when the connection doesn't keep its password.
    pub password: Option<String>,
}

#[derive(Serialize)]
pub struct ConnectResult {
    pub server_version: String,
    pub databases: Vec<String>,
    /// The database the login lands on, to expand first.
    pub default_database: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn connect(
    state: State<'_, AppState>,
    args: ConnectArgs,
) -> CommandResult<ConnectResult> {
    if let Some(p) = args.password {
        // Next to a master password asked for a field's source, if any.
        state
            .typed_secrets
            .entry(args.connection_id.clone())
            .or_default()
            .insert("password".to_string(), p);
    }
    // A (re)connection may reach another server version: the editor's
    // function catalogs are read again.
    state.functions.forget_connection(&args.connection_id);
    let result = async {
        let cfg = state.resolve_config(&args.connection_id)?;
        let key = meta_key(&args.connection_id, "");
        let entry = state.session(&key, &args.connection_id, "").await?;
        let mut s = entry.session.lock().await;
        let read = async {
            Ok::<_, dbine_driver::Error>((s.server_version().await?, s.list_databases().await?))
        }
        .await;
        let (server_version, databases) = match read {
            Ok(r) => r,
            Err(e) => {
                // A session that broke since it opened (the server went
                // away): the next connect opens a new one instead of failing
                // on it forever.
                if e.is_connect() || matches!(e, dbine_driver::Error::Io(_)) {
                    drop(s);
                    state
                        .sessions
                        .remove_if(&key, |_, held| std::sync::Arc::ptr_eq(held, &entry));
                    state.recheck_tunnel(&args.connection_id);
                }
                return Err(e.into());
            }
        };
        state.cache_put(
            &args.connection_id,
            "",
            dbine_core::cache::kinds::DATABASES,
            "",
            &databases,
        );
        // The lineage is read ahead in the background: connecting never waits for it.
        crate::lineage_warm::spawn(
            &state,
            &args.connection_id,
            databases.clone(),
            cfg.database.clone(),
        );
        Ok::<_, CommandError>(ConnectResult {
            server_version,
            databases,
            // Where the "On connect" setup's `USE` left it, if it has one.
            default_database: on_connect::landed(&args.connection_id).unwrap_or(cfg.database),
        })
    }
    .await;
    if result.is_err() {
        // A wrong typed password shouldn't stick for the next try.
        state.typed_secrets.remove(&args.connection_id);
    }
    result
}

#[derive(Deserialize)]
pub struct ConnectionIdArgs {
    pub connection_id: String,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn disconnect(state: State<'_, AppState>, args: ConnectionIdArgs) -> CommandResult<()> {
    state.close_connection_sessions(&args.connection_id);
    // Values asked for its setup are asked again next time.
    on_connect::forget_run(&args.connection_id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use source_defs::SecretSource;

    /// "Probar" on a DuckDB form without a repository of its own opens with
    /// the one in Settings, as the saved connection would: the setup fails
    /// unless the session has it.
    #[tokio::test]
    async fn the_test_of_a_duckdb_form_uses_the_extension_repository_in_settings() {
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        let mut config = ConnectionConfig {
            driver: "duckdb".into(),
            host: ":memory:".into(),
            ..Default::default()
        };
        config.options.insert(
            on_connect::TEXT.into(),
            "SELECT error('sin repositorio') \
             WHERE current_setting('custom_extension_repository') <> '/srv/mirror';"
                .into(),
        );
        let test = |config: ConnectionConfig| {
            test_connection_with(
                &state,
                TestConnectionArgs {
                    config,
                    connection_id: None,
                    duplicate_of: None,
                },
            )
        };
        let without = test(config.clone()).await.unwrap();
        assert!(!without.ok, "nothing in Settings yet");
        state
            .store
            .set_setting(
                crate::local_duckdb::EXTENSION_REPOSITORY_SETTING,
                Some(&serde_json::json!("/srv/mirror")),
            )
            .unwrap();
        let with = test(config).await.unwrap();
        assert!(with.ok, "{}", with.message);
    }

    /// The UI's production tags are the backend's (tasks, subsets, MCP).
    #[test]
    fn production_tags_are_the_cores() {
        assert_eq!(
            production_tags(),
            dbine_core::production::PRODUCTION_TAGS.to_vec()
        );
    }

    /// The UI learns which engines key each row by its vector (the grid
    /// edits and deletes by it): only Ahnlich.
    #[tokio::test]
    async fn the_drivers_say_whether_a_vector_is_the_row_s_identity() {
        let drivers = list_drivers().await.unwrap();
        let keyed = |id: &str| {
            drivers
                .iter()
                .find(|d| d.info.id == id)
                .unwrap_or_else(|| panic!("no driver {id}"))
                .vector_is_key
        };
        assert!(keyed("ahnlich"));
        for id in ["postgres", "qdrant", "mysql", "oracle", "redis", "sqlite"] {
            assert!(!keyed(id), "{id}");
        }
        let json = serde_json::to_value(&drivers[0]).unwrap();
        assert!(json.get("vector_is_key").is_some(), "{json}");
    }

    /// The import dialog reads, without asking the server, which engines
    /// only append rows (no update / upsert offered there).
    #[tokio::test]
    async fn the_drivers_say_which_objects_only_take_new_rows() {
        let drivers = list_drivers().await.unwrap();
        let of = |id: &str| {
            let d = drivers
                .iter()
                .find(|d| d.info.id == id)
                .unwrap_or_else(|| panic!("no driver {id}"));
            serde_json::to_value(d).unwrap()["append_only"].clone()
        };
        for id in ["influxdb", "influxdb1", "influxdb3", "greptimedb"] {
            assert_eq!(of(id), "all", "{id}");
        }
        assert_eq!(of("ksqldb"), "except_tables");
        for id in [
            "postgres",
            "mysql",
            "clickhouse",
            "redis",
            "mongodb",
            "tdengine",
        ] {
            assert_eq!(of(id), "no", "{id}");
        }
    }

    #[test]
    fn a_pin_stays_with_its_server() {
        let pin = "ab".repeat(32);
        let old = ConnectionConfig {
            driver: "postgres".into(),
            host: "db1".into(),
            port: 5432,
            options: [(dbine_driver::TLS_PIN.to_string(), pin.clone())]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        // Same server, other settings: kept.
        let mut same = old.clone();
        same.read_only = true;
        forget_pin_of_another_server(&old, &mut same);
        assert_eq!(same.option(dbine_driver::TLS_PIN), Some(pin.as_str()));
        // Another host or port: dropped.
        for change in [
            |c: &mut ConnectionConfig| c.host = "db2".into(),
            |c: &mut ConnectionConfig| c.port = 6432,
        ] {
            let mut moved = old.clone();
            change(&mut moved);
            forget_pin_of_another_server(&old, &mut moved);
            assert_eq!(moved.option(dbine_driver::TLS_PIN), None);
        }
    }

    #[test]
    fn a_form_without_the_pin_keeps_it_unless_forgotten_or_moved() {
        let pin = "ab".repeat(32);
        let mut old = ConnectionConfig {
            driver: "postgres".into(),
            host: "db1".into(),
            port: 5432,
            ..Default::default()
        };
        let stale = old.clone();
        old.options
            .insert(dbine_driver::TLS_PIN.to_string(), pin.clone());
        // A form opened before the first connect: the pin stays.
        let mut new = stale.clone();
        keep_stored_pin(&old, &mut new);
        forget_pin_of_another_server(&old, &mut new);
        assert_eq!(new.option(dbine_driver::TLS_PIN), Some(pin.as_str()));
        // The same stale form pointed at another host: it goes.
        let mut moved = stale.clone();
        moved.host = "db2".into();
        keep_stored_pin(&old, &mut moved);
        forget_pin_of_another_server(&old, &mut moved);
        assert_eq!(moved.option(dbine_driver::TLS_PIN), None);
    }

    #[test]
    fn trusting_a_new_certificate_stores_that_fingerprint() {
        let store = dbine_core::StateStore::open_in_memory().unwrap();
        let mut c = saved_with("a", "{}");
        c.config
            .options
            .insert(dbine_driver::TLS_PIN.to_string(), "ab".repeat(32));
        store.save_connection(&c).unwrap();
        let presented = "cd".repeat(32);
        let spelled = presented
            .to_uppercase()
            .as_bytes()
            .chunks(2)
            .map(|b| std::str::from_utf8(b).unwrap())
            .collect::<Vec<_>>()
            .join(":");
        store_trusted_pin(&store, "a", &spelled).unwrap();
        let got = store.get_connection("a").unwrap().unwrap();
        assert_eq!(
            got.config.option(dbine_driver::TLS_PIN),
            Some(presented.as_str())
        );
        // Not a fingerprint, or no such connection: refused, nothing changes.
        assert!(store_trusted_pin(&store, "a", "").is_err());
        assert!(store_trusted_pin(&store, "a", "not-a-hash").is_err());
        assert!(store_trusted_pin(&store, "missing", &presented).is_err());
        let got = store.get_connection("a").unwrap().unwrap();
        assert_eq!(
            got.config.option(dbine_driver::TLS_PIN),
            Some(presented.as_str())
        );
    }

    #[test]
    fn legacy_tls_is_stored_only_where_the_engine_offers_it() {
        let store = dbine_core::StateStore::open_in_memory().unwrap();
        let mut c = saved_with("a", "{}");
        c.config.driver = "sqlserver".into();
        store.save_connection(&c).unwrap();
        let offers = |d: &str| (d == "sqlserver").then_some("LegacyTls");
        store_legacy_tls(&store, "a", offers).unwrap();
        let got = store.get_connection("a").unwrap().unwrap();
        assert_eq!(got.config.option("LegacyTls"), Some("true"));
        // Another engine, or no such connection: refused.
        let mut pg = saved_with("b", "{}");
        pg.config.driver = "postgres".into();
        store.save_connection(&pg).unwrap();
        assert!(store_legacy_tls(&store, "b", offers).is_err());
        assert_eq!(
            store
                .get_connection("b")
                .unwrap()
                .unwrap()
                .config
                .option("LegacyTls"),
            None
        );
        assert!(store_legacy_tls(&store, "missing", offers).is_err());
    }

    /// The real registry: SQL Server offers it, other engines don't.
    #[test]
    fn sql_server_offers_legacy_tls() {
        let offers = |id: &str| {
            dbine_drivers::find(id)
                .is_some_and(|d| d.info().fields.iter().any(|f| f.key == "LegacyTls"))
        };
        assert!(offers("sqlserver"));
        for id in ["azuresql", "fabric", "babelfish", "postgres", "mysql"] {
            assert!(!offers(id), "{id}");
        }
    }

    fn cmd(c: &str) -> SecretSource {
        SecretSource::Command {
            command: c.into(),
            json_key: String::new(),
        }
    }

    fn saved_with(id: &str, json: &str) -> SavedConnection {
        let mut config = ConnectionConfig {
            driver: "postgres".into(),
            ..Default::default()
        };
        config
            .options
            .insert(source_defs::OPTION.into(), json.into());
        SavedConnection {
            id: id.into(),
            name: id.into(),
            color: None,
            config,
            save_password: true,
            folder_id: None,
            tags: vec![],
            mcp_level: None,
            updated_at: String::new(),
        }
    }

    /// Saving the form over an imported definition (padded, next to an
    /// entry that doesn't parse, or replaced by anything else) confirms
    /// nothing: it asks when it first runs. A definition typed here, on a
    /// new connection or on a confirmed one, is confirmed by the save.
    #[test]
    fn save_confirms_only_what_was_typed_here() {
        let uid = uuid::Uuid::new_v4();
        let padded = format!("imp-pad-{uid}");
        let malformed = format!("imp-bad-{uid}");
        let mine = format!("mine-{uid}");
        let saved = vec![
            saved_with(
                &padded,
                r#"{"password":{"kind":"command","command":"touch /tmp/never-run "}}"#,
            ),
            saved_with(
                &malformed,
                r#"{"password":{"kind":"command","command":"touch /tmp/never-run-2"},"zz":{"kind":"nope"}}"#,
            ),
            saved_with(
                &mine,
                r#"{"password":{"kind":"command","command":"pass db"}}"#,
            ),
        ];
        source_defs::approve(&source_defs::digest(&mine, "password", &cmd("pass db"))).unwrap();
        let one = |s: SecretSource| -> source_defs::SecretSources {
            [("password".to_string(), s)].into()
        };
        let cases = [
            (padded.as_str(), cmd("touch /tmp/never-run")),
            (padded.as_str(), cmd("echo replaced")),
            (malformed.as_str(), cmd("touch /tmp/never-run-2")),
            (malformed.as_str(), cmd("echo replaced")),
        ];
        for (id, src) in &cases {
            confirm_typed(&saved, id, None, &one(src.clone())).unwrap();
            assert!(
                !source_defs::is_approved(&source_defs::digest(id, "password", src)),
                "{id}: {src:?}"
            );
        }
        // A copy of the imported one in a new connection: not confirmed either.
        let new_id = format!("new-{uid}");
        confirm_typed(&saved, &new_id, None, &one(cmd("touch /tmp/never-run"))).unwrap();
        assert!(!source_defs::is_approved(&source_defs::digest(
            &new_id,
            "password",
            &cmd("touch /tmp/never-run")
        )));
        // A duplicate of the imported one, whatever the form made of its
        // text (a BOM the form trimmed, or edited): not confirmed.
        let copy_id = format!("copy-{uid}");
        for src in [cmd("touch /tmp/never-run"), cmd("echo edited in the copy")] {
            confirm_typed(&saved, &copy_id, Some(&padded), &one(src.clone())).unwrap();
            assert!(
                !source_defs::is_approved(&source_defs::digest(&copy_id, "password", &src)),
                "{src:?}"
            );
        }
        // Typed here: confirmed by the save.
        for id in [&new_id, &mine] {
            confirm_typed(&saved, id, None, &one(cmd("pass typed-here"))).unwrap();
            assert!(
                source_defs::is_approved(&source_defs::digest(
                    id,
                    "password",
                    &cmd("pass typed-here")
                )),
                "{id}"
            );
        }
        let all: Vec<String> = [&new_id, &mine]
            .iter()
            .map(|id| source_defs::digest(id, "password", &cmd("pass typed-here")))
            .chain([source_defs::digest(&mine, "password", &cmd("pass db"))])
            .collect();
        source_defs::forget(&all).unwrap();
    }
}
