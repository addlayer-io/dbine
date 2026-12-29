mod awake;
mod cli;
mod commands;
mod connstring;
mod dbdocs;
#[cfg(debug_assertions)]
mod devtools;
#[cfg(target_os = "macos")]
mod dock_macos;
mod enterprise;
mod error;
mod forwards;
mod identifier;
#[cfg(windows)]
mod jumplist_windows;
mod lineage_warm;
mod link;
mod lint;
mod local_duckdb;
mod mcp;
mod menu;
mod notebook;
mod on_connect;
mod open_files;
mod optimizer;
mod portable;
mod query_notice;
mod results_store;
mod samples;
mod sealed_store;
mod secret_sources;
mod ssh_config;
mod state;
mod sync;
mod tasks;
mod tunnels;
mod webview2_check;
mod windows;

use crate::state::AppState;
use dbine_core::StateStore;
use std::io::Write;
use tauri::Manager;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

/// Set once the UI has confirmed quitting (no background tasks, or the user
/// chose to cancel them): from then on an exit request goes through.
static QUIT_CONFIRMED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Quits the app after the UI's quit guard: saves the state of every window
/// (still alive here, so maximized/fullscreen are kept too), installs a
/// downloaded update (commands/updates.rs) and exits.
#[tauri::command]
fn quit_app(app: tauri::AppHandle) {
    prepare_exit(&app);
    commands::updates::install_on_quit(&app);
    app.exit(0);
}

/// The UI's quit guard went through (quitting, or restarting to finish an
/// update): let the exit request pass and save every window's state while
/// the windows are still alive.
pub(crate) fn prepare_exit(app: &tauri::AppHandle) {
    use tauri_plugin_window_state::AppHandleExt;
    QUIT_CONFIRMED.store(true, std::sync::atomic::Ordering::SeqCst);
    if let Err(e) = app.save_window_state(
        tauri_plugin_window_state::StateFlags::all()
            - tauri_plugin_window_state::StateFlags::VISIBLE,
    ) {
        tracing::warn!("saving the window state on quit: {e}");
    }
}

/// The exit didn't happen after all (an update that failed to install):
/// later exit requests go through the quit guard again.
pub(crate) fn cancel_exit() {
    QUIT_CONFIRMED.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// What must not outlive the process: on `RunEvent::Exit`, and before the
/// Windows updater ends the process itself (it never reaches that event).
pub(crate) fn exit_cleanup(app: &tauri::AppHandle) {
    // The built-in model's llama-server must not outlive the app.
    dbine_ai::embedded::shutdown();
    // Profilers put server settings back (a few seconds at most).
    let state = app.state::<AppState>();
    // AWS SSM and Kubernetes port forwards run as processes of their own.
    state.tunnels.close_all();
    // The app's lock goes: a scheduled run stops asking it for approvals.
    mcp::relay::stop();
    // The timeout's timer must be created inside the runtime.
    tauri::async_runtime::block_on(async {
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            commands::profiler::stop_all(&state),
        )
        .await;
        // Vault's database credentials held by open connections: revoked.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            secret_sources::release_all_leases(),
        )
        .await;
    });
    // The state's WAL into the file and emptied: nothing to replay at the
    // next start.
    match state.store.checkpoint_at_quit() {
        Ok(true) => {}
        Ok(false) => tracing::info!("state WAL left for the next checkpoint (busy)"),
        Err(e) => tracing::warn!("state WAL checkpoint at quit: {e}"),
    }
}

/// Resolved at startup; used by the panic hook + the `get_log_dir` command.
/// `OnceLock` because tauri's setup() is the first place we know the path.
pub(crate) static LOG_DIR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

pub fn log_dir() -> Option<&'static std::path::Path> {
    LOG_DIR.get().map(|p| p.as_path())
}

/// Append a single line directly to `app.log` (bypassing tracing). Used by
/// the panic hook so a crash logs even if the subscriber is mid-flush.
fn append_app_log_raw(line: &str) {
    let Some(dir) = LOG_DIR.get() else { return };
    let _ = std::fs::create_dir_all(dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("app.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before any driver opens a TLS connection (see Cargo.toml).
    dbine_tls::install_default_provider();
    let context = tauri::generate_context!();
    // The folders named after the old identifier are copied before Tauri
    // or a webview creates the new ones (identifier.rs); the old ones are
    // kept for an older version. Only the real app's: a test instance (its
    // own identifier) leaves them alone, and the Flathub build lives in its
    // own sandbox folders.
    let migrate = context.config().identifier == identifier::NEW_ID && !cfg!(feature = "flatpak");
    // Started by the OS scheduler: run the task with no window and exit,
    // before anything of the app starts (tasks/headless.rs).
    if let Some(id) = tasks::headless::requested() {
        if migrate {
            identifier::run(std::time::Duration::ZERO, false);
        }
        std::process::exit(tasks::headless::run(&id, &context.config().identifier));
    }
    // `dbine <command>` from a terminal or a CI job: answered the same way,
    // with nothing of the app started (cli/mod.rs).
    if let Some(args) = cli::requested() {
        std::process::exit(cli::main(args, &context.config().identifier, migrate));
    }
    // Without WebView2 no window can open: say so (the portable exe has no
    // installer to download it).
    #[cfg(windows)]
    if !webview2_check::ensure_runtime() {
        std::process::exit(1);
    }
    // The copy a portable exe's self-update set aside (portable.rs).
    #[cfg(windows)]
    if portable::is_portable(&context.config().identifier) {
        if let Ok(exe) = std::env::current_exe() {
            portable::cleanup_old(&exe);
        }
    }
    if migrate {
        // Waits for the old version to close after an update's relaunch.
        identifier::run(std::time::Duration::from_secs(20), true);
    }
    let builder = tauri::Builder::default();
    // First: a second launch (Jump List task, desktop action, a second
    // double click) only opens a window in this process. macOS's
    // LaunchServices already keeps one instance. Not in debug builds: a
    // `cargo tauri dev` run must not hand itself over to an installed release.
    #[cfg(all(any(windows, target_os = "linux"), not(debug_assertions)))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
        windows::handle_second_launch(app, argv, &cwd)
    }));
    builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // In-app updates; only Rust calls it (commands/updates.rs), the
        // webview has no updater permission.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // The menu bar (macOS): the UI sends it (`app_menu_set`) and gets its clicks.
        .on_menu_event(menu::on_event)
        // Focus order (for the target window), primary window, tasks.
        .on_window_event(windows::on_window_event)
        // Size, position and maximized state across launches. Not the
        // visibility: the window starts hidden and the UI shows it.
        .plugin(
            tauri_plugin_window_state::Builder::new()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        - tauri_plugin_window_state::StateFlags::VISIBLE,
                )
                .build(),
        )
        .setup(|app| {
            // 1. Where state + logs live (same directory).
            //    The old identifier's while its migration is deferred.
            let deferred = identifier::state_dirs_now().filter(|_| identifier::on_old_dirs());
            let dir = match &deferred {
                Some((config, _)) => config.clone(),
                None => app
                    .path()
                    .app_config_dir()
                    .unwrap_or_else(|_| std::env::temp_dir().join("dbine")),
            };
            let _ = std::fs::create_dir_all(&dir);
            let state_path = dir.join("dbine-state.sqlite");
            // Connection secrets: encrypted file next to the state, its key in the keychain.
            dbine_core::secrets::set_vault_path(dir.join("dbine-secrets.vault"));
            let logs_dir = dir.join("logs");
            let _ = std::fs::create_dir_all(&logs_dir);
            let _ = LOG_DIR.set(logs_dir.clone());

            // 2. Tracing to stdout (for `cargo tauri dev`) and to a daily
            //    rolling file (so a crashed GUI app leaves evidence behind).
            let (file_writer, file_guard) = tracing_appender::non_blocking(
                tracing_appender::rolling::daily(&logs_dir, "app.log"),
            );
            // Keep the guard for the whole process: dropping it would close
            // the writer mid-line.
            Box::leak(Box::new(file_guard));
            let _ = tracing_subscriber::registry()
                // The updater plugin logs a missing latest.json (releases up
                // to 0.1.3) as an ERROR; commands/updates.rs already logs
                // every check failure, with the GitHub fallback.
                .with(
                    EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| EnvFilter::new("info,tauri_plugin_updater=off")),
                )
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(false)
                        .with_writer(file_writer),
                )
                .with(tracing_subscriber::fmt::layer())
                .try_init();

            // 3. Panic hook: the default message goes to stderr, invisible
            //    in a GUI build; mirror it to app.log.
            let prev_hook = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                let ts = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
                append_app_log_raw(&format!("{ts} [PANIC] {info}"));
                tracing::error!(panic = %info, "process panic");
                prev_hook(info);
            }));

            tracing::info!(?state_path, ?logs_dir, "starting dbine");
            identifier::log_report();
            // A data compare cut short by a crash leaves its scratch DuckDB.
            commands::data_compare::purge_scratch();

            // 4. State store.
            let store = StateStore::open(&state_path).expect("open state store");
            // Files opened in the last run and not saved (open_files.rs).
            match store.purge_temporary_connections() {
                Ok(0) => {}
                Ok(n) => tracing::info!(n, "dropped the last run's opened files"),
                Err(e) => tracing::warn!("dropping the last run's opened files: {e}"),
            }
            // Files on the command line (Windows, Linux; "Open with DBine"):
            // the first window takes them when its UI starts.
            if let Ok(cwd) = std::env::current_dir() {
                open_files::queue(open_files::paths_from_args(std::env::args().skip(1), &cwd));
            }
            // Every window reloads what another one (or MCP, or a restore)
            // changed.
            let handle = app.handle().clone();
            store.set_change_hook(Box::new(move |change| {
                use tauri::Emitter;
                // The scheduled runs' approvals follow the tasks.
                mcp::relay::state_changed(&change.kind);
                let _ = handle.emit("state-changed", change);
            }));
            let state = AppState::new(store);
            commands::settings::apply_drivers_dir(&state);
            // 4c. The explorer's cache, next to the state (not part of it:
            //     never synced, rebuilt if lost; docs/explorer-cache.md).
            match dbine_core::ExplorerCache::open(&dir.join("cache.db")) {
                Ok(c) => {
                    let _ = state.cache.set(c);
                }
                Err(e) => tracing::warn!("explorer cache unavailable: {e}"),
            }
            // 5. Cloud backup: its manager and the background task.
            let _ = state.sync.set(sync::SyncManager::new(
                state.clone(),
                &dir,
                &app.config().identifier,
            ));
            // 4b. The local MCP server (off unless the user turned it on; docs/mcp.md).
            app.manage(mcp::McpRuntime::open(state.clone(), &dir));
            app.state::<mcp::McpRuntime>().attach(app.handle().clone());
            // The phone app's server (off unless the user turned it on;
            // docs/mobile-companion.md).
            app.manage(link::LinkRuntime::new(state.clone()));
            app.state::<link::LinkRuntime>()
                .attach(app.handle().clone());
            // The OS scheduler's entries follow the app (moved, updated).
            // Not while this start runs on the old identifier's folders: the
            // entries keep their old labels until the state is copied.
            #[cfg(not(debug_assertions))]
            if !identifier::on_old_dirs() {
                let state = state.clone();
                std::thread::spawn(move || commands::scheduled::resync_all(&state));
            }
            let store = state.store.clone();
            app.manage(state);
            state::set_app_handle(app.handle().clone());
            // Signed in to DBine Enterprise from a previous run: resume.
            enterprise::init(app.handle().clone(), store);
            app.manage(windows::TaskRegistry::default());
            app.manage(commands::projects::UnsavedRegistry::default());
            sync::start(app.handle().clone());
            // 6. AI assistant; the built-in model's files go in `models/`.
            let data_dir = match &deferred {
                Some((_, data)) => data.clone(),
                None => app.path().app_data_dir().unwrap_or_else(|_| dir.clone()),
            };
            app.manage(commands::ai::AiRuntime::new(data_dir.join("models")));
            // Migrations: the bulk transfer engine's state next to the app's
            // (runs cut by the last exit become resumable).
            app.manage(commands::migration::MigrationRuns::open(&dir));
            // 7. Engine libraries downloaded on first use (DuckDB) go in
            //    `components/`; their progress reaches the UI as an event.
            dbine_driver::runtime::set_components_dir(data_dir.join("components"));
            // The sample databases' files (samples.rs).
            samples::set_dir(data_dir.join("samples"));
            // AWS SSM and Kubernetes forwards a DBine that crashed left
            // running into the network: stopped (forwards_registry.rs).
            forwards::registry::init(data_dir.join("forwards"), true);
            let handle = app.handle().clone();
            dbine_driver::runtime::set_progress_sink(move |p| {
                use tauri::Emitter;
                let _ = handle.emit("component-download", p);
            });
            // Downloadable drivers: newer versions published apart from
            // the app (`drivers-changed` refreshes Configuración → Drivers).
            commands::drivers::start_updater(app.handle().clone());

            #[cfg(debug_assertions)]
            devtools::start(app.handle().clone());

            if let Some(win) = app.get_webview_window(windows::MAIN) {
                windows::watch_show(&win);
                open_files::attach(&win);
            }
            // "Nueva ventana" in the Dock menu (macOS) and the taskbar Jump
            // List (Windows); Linux's is in the .desktop file.
            #[cfg(target_os = "macos")]
            dock_macos::install(app.handle().clone());
            #[cfg(windows)]
            jumplist_windows::install("Nueva ventana");
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            quit_app,
            windows::window_new,
            windows::window_role,
            windows::window_close,
            windows::tasks_report,
            windows::tasks_running_all,
            windows::tasks_cancel_all_broadcast,
            windows::app_claim_startup,
            windows::quit_begin,
            windows::quit_end,
            #[cfg(debug_assertions)]
            devtools::dev_report,
            commands::health::health,
            commands::health::get_log_dir,
            commands::health::log_ui_error,
            commands::logs::logs_list,
            commands::logs::logs_page,
            commands::logs::logs_since,
            commands::logs::logs_export,
            commands::logs::logs_open_folder,
            commands::i18n::backend_catalog,
            commands::health::save_text_file,
            commands::health::save_binary_file,
            commands::connections::list_drivers,
            commands::connections::list_connections,
            commands::connections::production_tags,
            commands::connections::save_connection,
            commands::connections::delete_connection,
            commands::connections::trust_ssh_host,
            commands::connections::trust_tls_pin,
            commands::connections::allow_legacy_tls,
            commands::ssh_profiles::list_ssh_profiles,
            commands::ssh_profiles::save_ssh_profile,
            commands::ssh_profiles::delete_ssh_profile,
            commands::ssh_profiles::trust_ssh_profile_host,
            commands::ssh_profiles::ssh_config_hosts,
            commands::forwards::network_tools,
            commands::forwards::kube_contexts,
            commands::forwards::kube_namespaces,
            commands::forwards::kube_targets,
            commands::ssh_profiles::ssh_config_resolve,
            commands::ssh_profiles::approve_ssh_proxy_command,
            secret_sources::test_secret_source,
            secret_sources::approve_secret_source,
            on_connect::commands::approve_on_connect,
            on_connect::commands::set_on_connect_values,
            on_connect::commands::render_on_connect_template,
            on_connect::commands::check_on_connect,
            secret_sources::unlock_secret_source,
            secret_sources::browse::browse_secret_source,
            secret_sources::accounts::list_secret_accounts,
            secret_sources::accounts::rename_secret_account,
            secret_sources::accounts::delete_secret_account,
            secret_sources::accounts::zoho_connect_exchange,
            secret_sources::accounts::zoho_connect_finish,
            secret_sources::accounts::zoho_connect_cancel,
            secret_sources::accounts::open_zoho_api_console,
            secret_sources::accounts::connect_secret_account,
            secret_sources::accounts::detect_secret_account,
            secret_sources::accounts::open_secret_manager_page,
            commands::history::history_list,
            commands::history::history_of,
            commands::history::history_delete,
            commands::data_compare::data_compare,
            commands::data_compare::data_compare_cancel,
            commands::data_compare::data_compare_rows,
            commands::data_compare::data_compare_export,
            commands::data_compare_ai::data_compare_explain,
            commands::data_compare_ai::data_compare_ai_filter,
            commands::data_compare_ai::data_compare_key_hint,
            commands::data_compare::data_compare_script,
            commands::data_compare_query::data_compare_query,
            commands::data_compare_query::data_compare_query_columns,
            commands::security::security_principals,
            commands::security::security_unmapped_logins,
            commands::security::security_map_login_script,
            commands::security::security_grants,
            commands::security::security_privileges,
            commands::security::security_script,
            commands::backup::backup_list,
            commands::backup::backup_script,
            commands::backup::backup_default_path,
            commands::backup::backup_copy,
            commands::backup::backup_copy_delete,
            commands::connections::test_connection,
            commands::connections::connect,
            commands::connections::disconnect,
            commands::azure_firewall::azure_firewall_plan,
            commands::azure_firewall::azure_sql_add_firewall_rule,
            commands::azure_firewall::public_ip,
            commands::azure_firewall::open_azure_portal,
            enterprise::enterprise_status,
            enterprise::enterprise_sign_in,
            enterprise::enterprise_cancel_sign_in,
            enterprise::enterprise_sign_out,
            enterprise::enterprise_sync,
            enterprise::enterprise_request,
            enterprise::enterprise_extend,
            enterprise::enterprise_cancel_request,
            enterprise::enterprise_requests,
            enterprise::enterprise_notify,
            commands::folders::list_folders,
            commands::folders::save_folder,
            commands::folders::delete_folder,
            commands::folders::move_connection,
            commands::folders::reorder_explorer,
            commands::compare::schema_compare_load,
            commands::compare::schema_compare,
            commands::compare::schema_compare_ai_renames,
            commands::compare::schema_compare_convert,
            commands::compare::schema_sync_script,
            commands::compare::schema_sync_run,
            commands::compare_sources::schema_compare_load_side,
            commands::compare_sources::schema_snapshot_save,
            commands::compare_report::schema_compare_report,
            commands::conn_import::import_connections_detect,
            commands::conn_import::import_connections_scan,
            commands::conn_import::import_connections_apply,
            commands::explorer::list_databases,
            commands::explorer::list_objects,
            commands::explorer::list_database_objects,
            commands::explorer::list_schemas,
            commands::explorer::list_object_page,
            commands::explorer::get_permissions,
            commands::explorer::get_index_usage,
            commands::explorer::get_dependents,
            commands::explorer::get_references,
            commands::explorer::get_job_references,
            commands::explorer::get_lineage_graph,
            commands::lineage_cache::lineage_graph_cached,
            commands::lineage_cache::get_lineage_chunk,
            commands::lineage_cache::lineage_cache_clear,
            commands::cross::powerbi_authorize_admin,
            commands::cross::lineage_resolve_source,
            commands::cross::lineage_link_source,
            commands::cross::lineage_open_source,
            commands::cross::lineage_internal_list,
            commands::cross::lineage_internal_forget,
            commands::cross::lineage_internal_promote,
            commands::cross::lineage_locate_source,
            commands::cross::get_cross_users,
            commands::explorer::index_toggle_script,
            commands::explorer::refresh_statistics_script,
            commands::config_compare::server_settings,
            commands::config_compare::settings_script,
            commands::rename::rename_impact,
            commands::rename::rename_script,
            commands::rename::rename_database_impact,
            commands::rename::rename_database_script,
            commands::rename::rename_database_follow,
            commands::explorer::get_cached,
            commands::explorer::scan_keys,
            commands::explorer::get_columns,
            commands::explorer::get_definition,
            commands::explorer::browse_query,
            commands::explorer::filtered_browse_query,
            commands::vector_search::vector_search_query,
            commands::vector_map::vector_map,
            commands::query::execute_query,
            commands::estimate::query_estimate,
            commands::results::results_status,
            commands::results::results_runs,
            commands::results::results_outcome,
            commands::results::results_save,
            commands::results::results_hold,
            commands::results::results_release,
            commands::results::results_pin,
            commands::results::results_delete,
            commands::results::results_delete_tab,
            commands::results::results_keep_tabs,
            commands::results::results_clear,
            commands::sealed::sealed_get,
            commands::sealed::sealed_set,
            commands::sealed::sealed_delete,
            commands::sealed::sealed_prune,
            commands::export::export_rows_to_file,
            commands::export::export_query_to_file,
            commands::chart::chart_aggregate,
            commands::pivot::pivot_aggregate,
            commands::cells::cell_value,
            commands::cells::read_value_file,
            commands::schema::database_schema,
            commands::schema::table_ddl,
            commands::schema::insert_script,
            commands::schema::update_script,
            commands::schema::lookup_rows,
            commands::delete_preview::delete_preview,
            commands::library::list_library,
            commands::library::save_library_script,
            commands::library::delete_library_script,
            commands::library::import_library_files,
            commands::library::export_library,
            commands::library_git::library_git_status,
            commands::library_git::library_git_link,
            commands::library_git::library_git_unlink,
            commands::library_git::library_git_commit,
            commands::library_git::library_git_pull,
            commands::library_git::library_git_push,
            commands::library_git::library_git_sync,
            commands::library_git::library_git_resolve,
            commands::projects::list_projects,
            commands::projects::project_default_dir,
            commands::projects::project_inspect_folder,
            commands::projects::project_link,
            commands::projects::project_clone,
            commands::projects::project_update,
            commands::projects::project_relocate,
            commands::projects::project_unlink,
            commands::projects::project_set_binding,
            commands::projects::project_reorder,
            commands::projects::project_write_manifest,
            commands::projects::project_reveal,
            commands::projects::project_set_remote,
            commands::projects::project_set_identity,
            commands::projects::project_list_dir,
            commands::find_in_files::find_in_files,
            commands::find_in_files::find_in_files_cancel,
            commands::projects::project_read_file,
            commands::projects::project_write_file,
            commands::projects::project_stat_files,
            commands::projects::project_create_file,
            commands::projects::project_create_dir,
            commands::projects::project_rename,
            commands::projects::project_delete,
            commands::projects_git::project_status,
            commands::projects_git::project_diff,
            commands::projects_git::project_file_log,
            commands::projects_git::project_file_at,
            commands::projects_git::project_commit,
            commands::projects_git::project_pull,
            commands::projects_git::project_push,
            commands::projects_git::project_sync,
            commands::projects_git::project_conflict,
            commands::projects_git::project_operation,
            commands::projects_git::project_discard,
            commands::projects_git::project_git_cancel,
            commands::projects::files_report,
            commands::projects::files_unsaved_all,
            commands::projects::files_save_all_broadcast,
            commands::migration::migration_targets,
            commands::migration::migration_plan,
            commands::migration::migration_run,
            commands::migration::migration_set_parallel,
            commands::migration::migration_cancel_table,
            commands::migration::migration_run_now,
            commands::migration::migration_cancel,
            commands::migration::migration_runs,
            commands::migration::migration_resume,
            commands::migration::migration_retry_failed,
            commands::migration::migration_forget,
            commands::clone_table::clone_table,
            commands::clone_table::clone_table_cancel,
            commands::schema::create_database,
            commands::schema::create_database_script,
            commands::schema::create_database_choices,
            commands::schema::database_properties,
            commands::schema::alter_database_script,
            commands::schema::alter_database,
            commands::search::search_database,
            commands::value_search::search_values,
            commands::optimizer::optimizer_analyze,
            commands::optimizer::optimizer_ai,
            commands::optimizer::optimizer_compare,
            commands::optimizer::optimizer_cancel,
            commands::lint::lint_script,
            commands::lint::lint_rules,
            commands::lint::check_syntax,
            commands::query_builder::build_query,
            commands::query_builder::preview_built_query,
            commands::datagen::datagen_preview,
            commands::datagen::datagen_run,
            commands::subset::subset_plan,
            commands::subset::subset_run,
            commands::db_health::database_health,
            commands::dbdocs::dbdocs_outline,
            commands::dbdocs::dbdocs_generate,
            commands::dbdocs::dbdocs_open,
            commands::connstring::connection_string_info,
            commands::connstring::connection_string_build,
            commands::scheduled::scheduled_tasks_list,
            commands::scheduled::scheduled_task_check,
            commands::scheduled::scheduled_task_save,
            commands::scheduled::scheduled_task_delete,
            commands::scheduled::scheduled_task_enable,
            commands::scheduled::scheduled_task_run_now,
            commands::scheduled::scheduled_task_runs,
            commands::scheduled::scheduled_notebook_plan,
            commands::scheduled::scheduled_message_test,
            commands::mail::mail_settings_get,
            commands::mail::mail_settings_save,
            commands::mail::mail_test,
            commands::schema::drop_database,
            commands::schema::drop_objects,
            commands::schemas::schema_spec,
            commands::schemas::create_schema_script,
            commands::schemas::drop_schema_script,
            commands::schemas::schema_object_count,
            commands::scripts::generate_script,
            commands::scripts::run_script_file,
            commands::imports::preview_import_file,
            commands::imports::import_file,
            commands::query::cancel_query,
            commands::row_cap::count_result,
            commands::whole_result::read_whole_result,
            commands::query::close_session,
            commands::query::set_tab_autocommit,
            commands::query::commit_tab,
            commands::query::rollback_tab,
            commands::query::tab_transaction_state,
            commands::query::split_script,
            commands::multi_db::run_multi_db,
            commands::multi_db::cancel_multi_db,
            commands::queries::list_queries,
            commands::queries::get_query,
            commands::queries::save_query,
            commands::queries::query_versions,
            commands::queries::query_version,
            commands::queries::query_version_checkpoint,
            commands::queries::delete_query,
            commands::contexts::list_contexts,
            commands::contexts::save_context,
            commands::contexts::delete_context,
            commands::saved_migrations::list_saved_migrations,
            commands::saved_migrations::get_saved_migration,
            commands::saved_migrations::save_saved_migration,
            commands::saved_migrations::rename_saved_migration,
            commands::saved_migrations::link_saved_migration_run,
            commands::saved_migrations::duplicate_saved_migration,
            commands::saved_migrations::delete_saved_migration,
            commands::saved_diagrams::list_saved_diagrams,
            commands::saved_diagrams::get_saved_diagram,
            commands::saved_diagrams::save_saved_diagram,
            commands::saved_diagrams::save_saved_diagram_layout,
            commands::saved_diagrams::rename_saved_diagram,
            commands::saved_diagrams::duplicate_saved_diagram,
            commands::saved_diagrams::delete_saved_diagram,
            commands::settings::list_settings,
            commands::settings::set_setting,
            commands::settings::get_drivers_dir,
            commands::settings::set_drivers_dir,
            commands::settings::open_support_page,
            cli::install::cli_command_status,
            cli::install::cli_command_install,
            cli::install::cli_command_uninstall,
            link::commands::link_status,
            link::commands::link_configure,
            link::commands::link_invite,
            link::commands::link_cancel_invite,
            link::commands::link_answer,
            link::commands::link_remove_device,
            link::commands::link_set_device,
            mcp::commands::mcp_status,
            mcp::commands::mcp_configure,
            mcp::commands::mcp_create_client,
            mcp::commands::mcp_revoke_client,
            mcp::commands::mcp_activity,
            mcp::commands::mcp_sessions,
            mcp::commands::mcp_session_calls,
            mcp::commands::mcp_pending_approvals,
            mcp::commands::mcp_answer_approval,
            mcp::commands::mcp_clear_approve_all,
            mcp::commands::mcp_client_setups,
            mcp::commands::mcp_setup_preview,
            mcp::commands::mcp_install_client,
            mcp::commands::mcp_uninstall_client,
            menu::app_menu_set,
            commands::feedback::feedback_system_info,
            commands::feedback::feedback_open_issue_form,
            commands::updates::check_for_update,
            commands::updates::open_release_page,
            commands::updates::update_download,
            commands::updates::update_cancel,
            commands::updates::update_install_and_restart,
            commands::updates::update_state,
            commands::updates::whats_new,
            commands::drivers::drivers_packages,
            commands::drivers::drivers_install,
            commands::drivers::drivers_remove,
            commands::drivers::drivers_check_updates,
            commands::drivers::drivers_rollback,
            commands::sync::sync_status,
            commands::sync::sync_connect,
            commands::sync::sync_cancel_connect,
            commands::sync::sync_setup,
            commands::sync::sync_now,
            commands::sync::sync_upload_now,
            commands::sync::sync_restore_now,
            commands::sync::sync_set_auto,
            commands::sync::sync_set_passphrase,
            commands::sync::sync_change_passphrase,
            commands::sync::sync_disconnect,
            commands::sync::sync_local_backups,
            commands::sync::sync_restore_local,
            commands::monitor::monitor_snapshot,
            commands::monitor::monitor_blocking,
            commands::monitor::monitor_kill_session,
            commands::monitor::monitor_processes,
            commands::monitor::monitor_cancel_query,
            commands::top_statements::top_statements,
            commands::top_statements::top_statement_plan,
            commands::top_statements::top_statement_script,
            commands::jobs::jobs_list,
            commands::jobs::jobs_detail,
            commands::jobs::jobs_runs,
            commands::jobs::jobs_run,
            commands::jobs::jobs_stop,
            commands::jobs::jobs_set_enabled,
            commands::jobs::jobs_script,
            commands::jobs::scheduler_info,
            commands::jobs::scheduler_items,
            commands::jobs::scheduler_form,
            commands::jobs::scheduler_script,
            commands::jobs::scheduler_save,
            commands::jobs::scheduler_delete_script,
            commands::jobs::scheduler_delete,
            commands::jobs::scheduler_action_form,
            commands::jobs::scheduler_action_script,
            commands::jobs::scheduler_action,
            commands::jobs::jobs_run_from,
            commands::jobs::jobs_clear_history,
            commands::jobs::scheduler_logs,
            commands::functions::function_catalog,
            commands::functions::routine_parameters,
            commands::functions::local_function_catalog,
            commands::profiler::profiler_start,
            commands::profiler::profiler_poll,
            commands::profiler::profiler_stop,
            commands::ai::ai_detect,
            commands::ai::ai_api_save,
            commands::ai::ai_api_remove,
            commands::ai::ai_api_test,
            commands::ai::ai_chat,
            commands::ai::ai_fix_error,
            commands::ai::ai_approve,
            commands::ai::ai_approval_setting,
            commands::ai::ai_set_approval_setting,
            commands::ai::ai_cancel,
            commands::ai::ai_download_model,
            commands::ai::ai_embed,
            commands::ai::ai_embed_models,
            commands::ai::ai_delete_model,
            commands::ai::ai_start_ollama,
            commands::ai::ai_pull_ollama,
            commands::ai_task::ai_task_cancel,
            commands::notebook::notebook_parse,
            commands::notebook::notebook_serialize,
            commands::notebook::notebook_read,
            commands::notebook::notebook_write,
            commands::notebook::notebook_export,
            commands::notebook::notebook_open_link,
            commands::notebook::notebook_local_refs,
            commands::notebook::notebook_run_local,
            commands::notebook::notebook_render_params,
            commands::notebook::notebook_file_decision,
            commands::notebook::notebook_write_target,
            commands::notebook::notebook_write_prepare,
            commands::notebook::notebook_write_run,
            commands::notebook::notebook_file_grants,
            commands::notebook::notebook_file_grant_remove,
            commands::notebook::notebook_file_grants_clear,
            open_files::open_files_take,
            open_files::open_file,
            samples::samples_install,
            samples::samples_tour,
            samples::samples_remove,
        ])
        .build(context)
        .expect("error building tauri app")
        .run(|app, event| {
            // The last window went away without the UI's quit guard: the
            // target window's UI asks first when background tasks (of any
            // window) are running, then calls `quit_app`. `app.exit(n)` comes
            // with a code and goes through; with no window left there's no
            // one to ask. (An OS quit on macOS — Dock › Salir, app switcher,
            // logout — never gets here: `dock_macos` answers
            // `applicationShouldTerminate:`.)
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = &event
            {
                if !QUIT_CONFIRMED.load(std::sync::atomic::Ordering::SeqCst)
                    && windows::request_quit(app)
                {
                    api.prevent_exit();
                }
            }
            // Dock click with every window minimized or hidden (macOS).
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } = &event
            {
                windows::reopen(app);
            }
            // Files opened from Finder ("Open with", a double click, a drop
            // on the Dock icon), at launch and while running.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = &event {
                open_files::received(
                    app,
                    urls.iter().filter_map(|u| u.to_file_path().ok()).collect(),
                    None,
                );
            }
            if let tauri::RunEvent::Exit = event {
                // An OS quit that didn't need the UI (no tasks running):
                // the downloaded update installs too. After `quit_app` it
                // was already taken. Windows ends the process in there,
                // after running `exit_cleanup` (`on_before_exit`).
                commands::updates::install_on_quit(app);
                exit_cleanup(app);
            }
        });
}
