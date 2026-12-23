//! `dbine <command>`: the command line, answered by the app's own executable
//! before anything of the app starts (no window, no Dock icon, no updater,
//! no MCP server, no sync). It opens the same state, vault and keychain as
//! the instance it belongs to, and logs to its `logs/app.log`. See
//! docs/cli.md.
//!
//! Exit codes: 0 it worked; 1 differences found (`compare --fail-on-diff`);
//! 2 any error, refusal or usage error.

pub(crate) mod args;
mod atomic;
mod compare;
pub(crate) mod connections;
#[cfg(windows)]
mod console_windows;
mod docs;
mod export;
pub(crate) mod install;
mod labels;
mod run;
mod snapshot;

use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use crate::tasks::i18n::{system_language, translate, ui_language};
use args::{Command, Parsed};
use serde_json::{Map, Value};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

pub(crate) const OK: i32 = 0;
pub(crate) const DIFFERENCES: i32 = 1;
pub(crate) const ERROR: i32 = 2;
/// Ctrl+C during an export to a file (the shell's 128 + SIGINT).
pub(crate) const INTERRUPTED: i32 = 130;

/// Where `export --out -` writes its rows (stdout; a buffer in tests).
pub(crate) type DataOut = Box<dyn Write + Send>;

/// What a command did.
#[derive(Debug, Default)]
pub(crate) struct Outcome {
    /// The human summary, in Spanish (translated when printed).
    pub lines: Vec<String>,
    /// To stderr (human) or `"warnings"` (JSON).
    pub warnings: Vec<String>,
    /// The JSON's own fields, snake_case.
    pub data: Map<String, Value>,
    /// OK, DIFFERENCES, or ERROR when the command ran and failed (a
    /// script's statement errors): its data still prints.
    pub exit: i32,
    /// `export --out -`: stdout is the data's.
    pub to_stderr: bool,
}

impl Outcome {
    fn text(lines: impl IntoIterator<Item = String>) -> Self {
        Self {
            lines: lines.into_iter().collect(),
            ..Default::default()
        }
    }
}

/// The command line's arguments when argv[1] is one of its words.
pub fn requested() -> Option<Vec<String>> {
    cli_args(
        std::env::args_os()
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned()),
        &|p| std::path::Path::new(p).exists(),
    )
}

/// The command line's arguments: argv[1] is one of its words, a mistyped
/// one (a word that reads as a command and isn't a file here, `exists`), or
/// a lone `--json` or mistyped `--help`. Anything else is the app's: files
/// to open, `--new-window`.
pub(crate) fn cli_args(
    args: impl Iterator<Item = String>,
    exists: &dyn Fn(&str) -> bool,
) -> Option<Vec<String>> {
    let args: Vec<String> = args.collect();
    let first = args.first()?;
    let cli = args::is_cli(first)
        || (args::looks_like_command(first) && !exists(first))
        || args::lone_cli_flag(first);
    cli.then_some(args)
}

thread_local! {
    /// The last panic on this thread, with where it happened, for `guarded`.
    static LAST_PANIC: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

/// The panic hook only records (and logs): a driver that catches its own
/// panic (`catch_unwind`, as Oracle's and Power BI's do) goes on as in the
/// app, and nothing reaches the terminal for it. `guarded` reports the ones
/// nobody caught.
fn record_panics() {
    std::panic::set_hook(Box::new(|info| {
        let what = panic_text(info.payload());
        let at = info
            .location()
            .map(|l| format!(" ({}:{})", l.file(), l.line()))
            .unwrap_or_default();
        tracing::warn!("command line: panic: {what}{at}");
        LAST_PANIC.with(|p| *p.borrow_mut() = Some((what, at)));
    }));
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// Run the command; a panic nobody caught ends it with the error code (2)
/// and its message, never the runtime's 101 and a backtrace hint.
fn guarded(command: impl FnOnce() -> i32) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(command)) {
        Ok(code) => code,
        Err(payload) => {
            // Where it happened, when the hook saw this one (not an older
            // panic a driver caught).
            let what = panic_text(payload.as_ref());
            let at = LAST_PANIC
                .with(|p| p.borrow_mut().take())
                .filter(|(w, _)| *w == what)
                .map(|(_, at)| at)
                .unwrap_or_default();
            tracing::error!("command line: internal error: {what}{at}");
            let _ = writeln!(
                std::io::stderr(),
                "dbine: {}",
                safe_text(&format!("error interno de DBine: {what}{at}"))
            );
            ERROR
        }
    }
}

/// Text for a terminal: control characters (escape sequences, carriage
/// returns…) shown escaped, line breaks and tabs kept.
pub(crate) fn safe_text(s: &str) -> String {
    let escaped = |c: char| c.is_control() && c != '\n' && c != '\t';
    if !s.chars().any(escaped) {
        return s.to_string();
    }
    s.chars()
        .map(|c| {
            if escaped(c) {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// One value of a line (an object's name, a side's label, a path that came
/// from a snapshot or a repository): every control character escaped, line
/// breaks too, so it can't start a line of its own.
pub(crate) fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// The command's name for the output, from argv[1] (help, version…).
fn word_name(args: &[String]) -> &str {
    match args.first().map(String::as_str) {
        Some("--version" | "-V") => "version",
        Some("--help" | "-h" | "help") | None => "help",
        Some(w) => w,
    }
}

/// `export --out -` (in either flag form): stdout carries the rows, so
/// every summary, JSON object and error goes to stderr.
fn stdout_is_data(args: &[String]) -> bool {
    args.first().is_some_and(|w| w == "export")
        && (args.iter().any(|a| a == "--out=-")
            || args.windows(2).any(|w| w[0] == "--out" && w[1] == "-"))
}

/// Run `dbine <args…>` and return the exit code. `identifier`: this build's
/// (a test instance's own folders and keychain service are its).
pub fn main(args: Vec<String>, identifier: &str, migrate: bool) -> i32 {
    #[cfg(windows)]
    console_windows::attach();
    record_panics();
    guarded(|| command_main(args, identifier, migrate))
}

fn command_main(args: Vec<String>, identifier: &str, migrate: bool) -> i32 {
    let (mut out, mut err) = (std::io::stdout(), std::io::stderr());
    let quiet = stdout_is_data(&args);
    let json = args.iter().skip(1).any(|a| a == "--json");
    let parsed = match args::parse(&args) {
        Ok(p) => p,
        Err(e) => {
            let lang = system_language();
            return render_to(
                word_name(&args),
                Err(e),
                json,
                &lang,
                quiet,
                &mut out,
                &mut err,
            );
        }
    };
    if let Some(result) = without_state(&parsed.command) {
        let lang = system_language();
        return render_to(
            parsed.command.name(),
            result,
            parsed.json,
            &lang,
            quiet,
            &mut out,
            &mut err,
        );
    }
    // A test build keeps to its own keychain items, before any is read.
    crate::identifier::use_instance_keychain(identifier);
    // The old identifier's folders are copied before anything here creates
    // the new ones, as the scheduled runs do.
    if migrate {
        crate::identifier::run(Duration::ZERO, false);
    }
    let state_error =
        |e: String| CommandError::State(format!("no se pudo abrir el estado de DBine: {e}"));
    let Some((dir, data_dir)) = dirs(identifier) else {
        let e = state_error("no se encontró la carpeta del usuario".into());
        let lang = system_language();
        return render_to(
            parsed.command.name(),
            Err(e),
            parsed.json,
            &lang,
            quiet,
            &mut out,
            &mut err,
        );
    };
    let _guard = crate::tasks::headless::init_logging(&dir);
    crate::identifier::log_report();
    let state = match crate::tasks::headless::open_state(&dir, &data_dir) {
        Ok(s) => s,
        Err(e) => {
            let lang = system_language();
            return render_to(
                parsed.command.name(),
                Err(state_error(e)),
                parsed.json,
                &lang,
                quiet,
                &mut out,
                &mut err,
            );
        }
    };
    tracing::info!(command = parsed.command.name(), "command line");
    run(
        &state,
        parsed,
        Box::new(std::io::stdout()),
        &mut out,
        &mut err,
    )
}

/// The state and components folders of the instance `identifier` names:
/// the app's (the old identifier's while its copy is pending), or a test
/// instance's own.
pub(crate) fn dirs(identifier: &str) -> Option<(PathBuf, PathBuf)> {
    crate::identifier::state_dirs_of(identifier)
}

/// Run a parsed command on an open state, print it, and return the exit code.
pub(crate) fn run(
    state: &AppState,
    parsed: Parsed,
    data_out: DataOut,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let name = parsed.command.name();
    let quiet = matches!(&parsed.command, Command::Export(e) if e.out == "-");
    let to_file = matches!(&parsed.command, Command::Export(e) if e.out != "-");
    let lang = ui_language(state);
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let e = CommandError::Internal(format!("no se pudo iniciar: {e}"));
            return render_to(name, Err(e), parsed.json, &lang, quiet, out, err);
        }
    };
    // Ctrl+C: an AWS SSM or Kubernetes forward is a process of its own
    // (another process group, so the terminal's signal doesn't reach it):
    // it stops here. An export's temporary file goes too.
    let cancelled = to_file.then(|| translate(&lang, "Exportación cancelada."));
    let tunnels = state.tunnels.clone();
    rt.spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tunnels.close_all();
            if let Some(cancelled) = cancelled {
                crate::commands::export::remove_temporary_files();
                let _ = writeln!(std::io::stderr(), "dbine: {cancelled}");
            }
            std::process::exit(INTERRUPTED);
        }
    });
    let result = rt.block_on(execute(state, parsed.command, data_out));
    let code = render_to(name, result, parsed.json, &lang, quiet, out, err);
    // What the command opened closes with it, on its runtime: the sessions
    // (and their tunnels) live on tasks of this runtime, which ends here.
    rt.block_on(async {
        let ids: std::collections::BTreeSet<String> = state
            .sessions
            .iter()
            .map(|e| e.value().connection_id.clone())
            .collect();
        for id in ids {
            state.close_connection_sessions(&id);
        }
        // Forwards whose processes run on their own: stopped before leaving.
        state.tunnels.close_all();
    });
    // A keychain call still blocked (its prompt): don't wait for it.
    rt.shutdown_timeout(Duration::from_secs(2));
    code
}

/// What needs no state: the help, the version, and the commands to come.
fn without_state(command: &Command) -> Option<CommandResult<Outcome>> {
    Some(match command {
        Command::Help { topic } => {
            let text = args::help(topic.as_deref());
            // Whole: the catalogs hold each help text as one message.
            let mut o = Outcome::text([text.to_string()]);
            o.data.insert("text".into(), text.into());
            Ok(o)
        }
        Command::Version => {
            let version = env!("CARGO_PKG_VERSION");
            let mut o = Outcome::text([format!("dbine {version}")]);
            o.data.insert("version".into(), version.into());
            Ok(o)
        }
        Command::Later { name } => Err(CommandError::BadRequest(format!(
            "«{name}» llega en una próxima versión: mirá «dbine --help»"
        ))),
        _ => return None,
    })
}

/// Run a command.
pub(crate) async fn execute(
    state: &AppState,
    command: Command,
    data_out: DataOut,
) -> CommandResult<Outcome> {
    match command {
        Command::Compare(cmd) => compare::run(state, cmd).await,
        Command::Snapshot(cmd) => snapshot::run(state, cmd).await,
        Command::Export(cmd) => export::run(state, cmd, data_out).await,
        Command::Docs(cmd) => docs::run(state, cmd).await,
        Command::Run(cmd) => run::run(state, cmd).await,
        // Help, version and what's to come: they need no state.
        stateless => without_state(&stateless).unwrap_or_else(|| Ok(Outcome::default())),
    }
}

/// A text file as UTF-8, its byte order mark left out (`-`: stdin).
pub(crate) fn read_text(path: &str, flag: &str) -> CommandResult<String> {
    let bytes = if path == "-" {
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut std::io::stdin(), &mut b).map_err(|e| {
            CommandError::BadRequest(format!("no se pudo leer la entrada estándar ({flag}): {e}"))
        })?;
        b
    } else {
        std::fs::read(path).map_err(|e| {
            CommandError::BadRequest(format!("no se pudo leer {path} ({flag}): {e}"))
        })?
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| CommandError::BadRequest(format!("{flag}: el archivo no es texto UTF-8")))?;
    Ok(text
        .strip_prefix('\u{feff}')
        .map(str::to_string)
        .unwrap_or(text))
}

/// An error as the command line says it: what the app would ask in a
/// dialog becomes what to do in the app.
fn message(e: &CommandError) -> String {
    match e {
        CommandError::PasswordRequired(None) => "la conexión no tiene la contraseña guardada: guardala en DBine (la línea de comandos no pide contraseñas)".into(),
        CommandError::PasswordRequired(Some(why)) => format!(
            "no hay contraseña para la conexión ({why}): guardala en DBine (la línea de comandos no pide contraseñas)"
        ),
        CommandError::SshUnknownHost { host, port, fingerprint } => format!(
            "el servidor SSH {host}:{port} no es conocido: conectate una vez desde DBine para verificar su huella ({fingerprint}) y aceptarla"
        ),
        other => other.to_string(),
    }
}

/// Print a command's result (human or JSON) and return its exit code.
/// The command line itself uses [`render_to`], which also knows when stdout
/// carries data.
#[cfg(test)]
pub(crate) fn render(
    command: &str,
    result: CommandResult<Outcome>,
    json: bool,
    lang: &str,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    render_to(command, result, json, lang, false, out, err)
}

/// [`render`]; `quiet`: stdout carries data (`export --out -`), so even an
/// error goes to stderr.
fn render_to(
    command: &str,
    result: CommandResult<Outcome>,
    json: bool,
    lang: &str,
    quiet: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    let tr = |s: &str| translate(lang, s);
    let code = match result {
        Ok(o) => {
            let failed = o.exit == ERROR;
            let to_err = quiet || o.to_stderr;
            if json {
                let mut obj = Map::new();
                obj.insert("command".into(), command.into());
                obj.insert("ok".into(), (!failed).into());
                obj.insert("exit".into(), o.exit.into());
                obj.extend(o.data);
                obj.insert(
                    "warnings".into(),
                    o.warnings.iter().map(|w| Value::from(tr(w))).collect(),
                );
                let to: &mut dyn Write = if to_err { &mut *err } else { &mut *out };
                let _ = writeln!(to, "{}", Value::Object(obj));
            } else {
                let to: &mut dyn Write = if to_err || failed {
                    &mut *err
                } else {
                    &mut *out
                };
                for line in &o.lines {
                    let _ = writeln!(to, "{}", safe_text(&tr(line)));
                }
                for w in &o.warnings {
                    let _ = writeln!(err, "{}", tr(&format!("atención: {}", one_line(w))));
                }
            }
            o.exit
        }
        Err(e) => {
            let msg = tr(&message(&e));
            if json {
                let obj = serde_json::json!({
                    "command": command,
                    "ok": false,
                    "exit": ERROR,
                    "error": msg,
                });
                let to: &mut dyn Write = if quiet { &mut *err } else { &mut *out };
                let _ = writeln!(to, "{obj}");
            } else {
                let _ = writeln!(err, "dbine: {}", safe_text(&msg));
            }
            ERROR
        }
    };
    let _ = out.flush();
    let _ = err.flush();
    code
}

#[cfg(test)]
pub(crate) mod testing {
    use crate::state::AppState;
    use dbine_core::state::SavedConnection;
    use dbine_core::StateStore;
    use dbine_driver::ConnectionConfig;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// SQLite files as saved connections; the folder goes when it drops.
    pub(crate) struct World {
        pub state: AppState,
        pub dir: PathBuf,
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl World {
        /// The SQLite file of connection `id`.
        pub fn file(&self, id: &str) -> PathBuf {
            self.dir.join(format!("{id}.sqlite"))
        }

        /// Read one value from connection `id`'s file.
        pub fn value(&self, id: &str, sql: &str) -> rusqlite::Result<i64> {
            rusqlite::Connection::open(self.file(id))?.query_row(sql, [], |r| r.get(0))
        }
    }

    /// One saved SQLite connection per `(id, name, sql, tags)`, its file made
    /// with `sql`, in a state of its own (never the user's).
    pub(crate) fn world(name: &str, conns: &[(&str, &str, &str, &[&str])]) -> World {
        let dir = std::env::temp_dir().join(format!("dbine-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        // The texts as written, whatever the system's language.
        state
            .store
            .set_setting("ui.language", Some(&serde_json::json!("es")))
            .unwrap();
        for (id, cname, sql, tags) in conns {
            let file = dir.join(format!("{id}.sqlite"));
            rusqlite::Connection::open(&file)
                .unwrap()
                .execute_batch(sql)
                .unwrap();
            state
                .store
                .save_connection(&SavedConnection {
                    id: id.to_string(),
                    name: cname.to_string(),
                    color: None,
                    config: ConnectionConfig {
                        driver: "sqlite".into(),
                        host: file.to_string_lossy().into_owned(),
                        ..Default::default()
                    },
                    save_password: false,
                    folder_id: None,
                    tags: tags.iter().map(|t| t.to_string()).collect(),
                    mcp_level: None,
                    updated_at: String::new(),
                })
                .unwrap();
        }
        World { state, dir }
    }

    /// A writer whose bytes the test reads back.
    #[derive(Clone, Default)]
    pub(crate) struct SharedBuf(pub Arc<Mutex<Vec<u8>>>);

    impl SharedBuf {
        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Parse and run `args` on `state`: (exit, stdout, stderr, data).
    pub(crate) fn cli(state: &AppState, args: &[&str]) -> (i32, String, String, SharedBuf) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let parsed = super::args::parse(&args).unwrap();
        let data = SharedBuf::default();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = super::run(state, parsed, Box::new(data.clone()), &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
            data,
        )
    }

    /// The one JSON object a `--json` run printed.
    pub(crate) fn json_of(text: &str) -> serde_json::Value {
        serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("{e}: {text}"))
    }

    /// For the live tests: a state of its own with one connection "live"
    /// from the URL in `env` (else `default`), its password typed, never
    /// read from the keychain.
    pub(crate) fn live_state(env: &str, default: &str, driver: &str) -> AppState {
        let url = std::env::var(env).unwrap_or_else(|_| default.into());
        let u = url::Url::parse(&url).unwrap();
        let state = AppState::new(StateStore::open_in_memory().unwrap());
        state
            .store
            .set_setting("ui.language", Some(&serde_json::json!("es")))
            .unwrap();
        state
            .store
            .save_connection(&SavedConnection {
                id: "live".into(),
                name: "live".into(),
                color: None,
                config: ConnectionConfig {
                    driver: driver.into(),
                    host: u.host_str().unwrap().into(),
                    port: u.port().unwrap_or_default(),
                    username: Some(u.username().into()),
                    database: u.path().trim_start_matches('/').to_string(),
                    // The test container's own certificate.
                    trust_server_certificate: driver == "sqlserver",
                    ..Default::default()
                },
                save_password: false,
                folder_id: None,
                tags: Vec::new(),
                mcp_level: None,
                updated_at: String::new(),
            })
            .unwrap();
        state.typed_secrets.insert(
            "live".into(),
            [(
                "password".to_string(),
                u.password().unwrap_or_default().to_string(),
            )]
            .into_iter()
            .collect(),
        );
        state
    }

    /// `dbine run` of `sql` on connection "live", database `db`: the exit code.
    pub(crate) fn live_run(state: &AppState, db: &str, sql: &str) -> i32 {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "dbine-cli-sql-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.sql");
        std::fs::write(&file, sql).unwrap();
        let (code, _, err, _) = cli(
            state,
            &[
                "run",
                "--connection",
                "live",
                "--database",
                db,
                "--file",
                file.to_str().unwrap(),
            ],
        );
        let _ = std::fs::remove_dir_all(&dir);
        if code != 0 {
            eprintln!("{sql}: {err}");
        }
        code
    }
}

#[cfg(test)]
mod tests {
    use super::testing::json_of;
    use super::*;
    use serde_json::json;

    fn strings(a: &[&str]) -> impl Iterator<Item = String> {
        a.iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn rendered(
        command: &str,
        result: CommandResult<Outcome>,
        json: bool,
        lang: &str,
    ) -> (i32, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = render(command, result, json, lang, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn data(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn requested_only_for_cli_words() {
        assert_eq!(
            cli_args(strings(&["compare", "--source", "x"]), &|_: &str| false),
            Some(vec!["compare".to_string(), "--source".into(), "x".into()])
        );
        let none = |_: &str| false;
        assert_eq!(cli_args(strings(&["/tmp/a.sqlite"]), &none), None);
        assert_eq!(cli_args(strings(&[]), &none), None);
        assert_eq!(cli_args(strings(&["--run-task", "t"]), &none), None);
        assert_eq!(cli_args(strings(&["--new-window"]), &none), None);
        // A mistyped command, or a lone --json: the command line answers.
        assert!(cli_args(strings(&["comapre", "--source", "x"]), &none).is_some());
        assert!(cli_args(strings(&["--json"]), &none).is_some());
        // A file with that name here is the app's to open.
        let file = |p: &str| p == "ventas";
        assert_eq!(cli_args(strings(&["ventas"]), &file), None);
        assert!(cli_args(strings(&["ventas"]), &none).is_some());
    }

    /// Control characters from a server or a snapshot never reach the
    /// terminal as they are.
    #[test]
    fn control_characters_are_shown_escaped() {
        let o = Outcome {
            lines: vec!["tabla \u{1b}[31mroja\nsegunda línea\r".into()],
            warnings: vec!["aviso\ncon salto".into()],
            ..Default::default()
        };
        let (_, out, err) = rendered("compare", Ok(o), false, "es");
        assert_eq!(out, "tabla \\u{1b}[31mroja\nsegunda línea\\r\n");
        assert_eq!(err, "atención: aviso\\ncon salto\n");
        let (_, _, err) = rendered(
            "run",
            Err(CommandError::Sql("mal\u{7}".into())),
            false,
            "es",
        );
        assert_eq!(err, "dbine: mal\\u{7}\n");
        assert_eq!(one_line("a\nb\tc"), "a\\nb\\tc");
        // A server's tabs and line breaks stay as they are.
        assert_eq!(safe_text("col\tcol\nfin\r"), "col\tcol\nfin\\r");
    }

    /// A panic a driver catches (`catch_unwind`, as Oracle's and Power BI's
    /// do) never ends the command (run in a child test process).
    #[test]
    fn a_panic_caught_inside_doesnt_end_the_command() {
        if std::env::var("DBINE_CLI_CAUGHT_CHILD").is_ok() {
            record_panics();
            let code = guarded(|| {
                let caught = std::panic::catch_unwind(|| panic!("de un driver"));
                assert!(caught.is_err());
                0
            });
            std::process::exit(code);
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::tests::a_panic_caught_inside_doesnt_end_the_command",
                "--nocapture",
            ])
            .env("DBINE_CLI_CAUGHT_CHILD", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{said}");
        assert!(!said.contains("error interno"), "{said}");
    }

    /// A panic ends the command with 2 and its message (run in a child
    /// test process, which it ends).
    #[test]
    fn a_panic_exits_with_2() {
        if std::env::var("DBINE_CLI_PANIC_CHILD").is_ok() {
            record_panics();
            std::process::exit(guarded(|| panic!("algo salió mal")));
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "cli::tests::a_panic_exits_with_2", "--nocapture"])
            .env("DBINE_CLI_PANIC_CHILD", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{said}");
        assert!(
            said.contains("dbine: error interno de DBine: algo salió mal"),
            "{said}"
        );
    }

    #[test]
    fn json_output_shape() {
        let o = Outcome {
            lines: vec!["x".into()],
            data: data(json!({"rows": 3})),
            warnings: vec!["w".into()],
            exit: OK,
            to_stderr: false,
        };
        let (code, out, err) = rendered("export", Ok(o), true, "es");
        assert_eq!(code, 0);
        assert_eq!(
            json_of(&out),
            json!({"command":"export","ok":true,"exit":0,"rows":3,"warnings":["w"]})
        );
        assert!(out.ends_with('\n') && out.trim().lines().count() == 1);
        assert_eq!(err, "");
    }

    #[test]
    fn errors_exit_2_in_both_forms() {
        let (code, out, err) = rendered(
            "run",
            Err(CommandError::BadRequest("malo".into())),
            false,
            "es",
        );
        assert_eq!(code, 2);
        assert_eq!(err, "dbine: malo\n");
        assert_eq!(out, "");
        let (code, out, err) = rendered(
            "run",
            Err(CommandError::BadRequest("malo".into())),
            true,
            "es",
        );
        assert_eq!(code, 2);
        assert_eq!(
            json_of(&out),
            json!({"command":"run","ok":false,"exit":2,"error":"malo"})
        );
        assert_eq!(err, "");
        // Never 0 or 1 for an error, whatever it is.
        for e in [
            CommandError::Sql("x".into()),
            CommandError::Cancelled,
            CommandError::PasswordRequired(None),
        ] {
            assert_eq!(rendered("run", Err(e), true, "es").0, ERROR);
        }
    }

    /// A help text is one message in the catalogs: it's translated whole.
    #[test]
    fn help_is_translated_whole() {
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        let o = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(execute(
                &state,
                Command::Help {
                    topic: Some("run".into()),
                },
                Box::new(std::io::sink()),
            ))
            .unwrap();
        assert_eq!(o.lines, vec![args::help(Some("run")).to_string()]);
    }

    #[test]
    fn human_lines_are_translated() {
        let (code, out, _) = rendered(
            "compare",
            Ok(Outcome::text([
                "Las bases tienen el mismo esquema.".to_string()
            ])),
            false,
            "en",
        );
        assert_eq!(code, 0);
        assert_eq!(out, "The databases have the same schema.\n");
    }

    #[test]
    fn to_stderr_moves_everything_but_data() {
        for json in [false, true] {
            let o = Outcome {
                lines: vec!["3 filas".into()],
                warnings: vec!["w".into()],
                data: data(json!({"rows": 3})),
                exit: OK,
                to_stderr: true,
            };
            let (code, out, err) = rendered("export", Ok(o), json, "es");
            assert_eq!(code, 0);
            assert_eq!(out, "", "json={json}");
            assert!(err.contains('3'), "json={json}: {err}");
        }
        // An error of `export --out -` too.
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = render_to(
            "export",
            Err(CommandError::Sql("x".into())),
            true,
            "es",
            true,
            &mut out,
            &mut err,
        );
        assert_eq!(code, ERROR);
        assert!(out.is_empty());
        assert_eq!(json_of(&String::from_utf8(err).unwrap())["error"], "x");
        assert!(stdout_is_data(&[
            "export".into(),
            "--out".into(),
            "-".into()
        ]));
        assert!(stdout_is_data(&["export".into(), "--out=-".into()]));
        assert!(!stdout_is_data(&[
            "export".into(),
            "--out".into(),
            "x.csv".into()
        ]));
        assert!(!stdout_is_data(&[
            "run".into(),
            "--file".into(),
            "-".into()
        ]));
    }

    #[test]
    fn password_required_says_how() {
        let (code, _, err) = rendered(
            "run",
            Err(CommandError::PasswordRequired(None)),
            false,
            "es",
        );
        assert_eq!(code, 2);
        assert!(err.contains("guardala en DBine"), "{err}");
        let (_, _, err) = rendered(
            "run",
            Err(CommandError::SshUnknownHost {
                host: "h".into(),
                port: 22,
                fingerprint: "SHA256:x".into(),
            }),
            false,
            "es",
        );
        assert!(err.contains("desde DBine"), "{err}");
    }

    #[test]
    fn failed_outcome_keeps_its_data() {
        let o = Outcome {
            lines: vec!["2 sentencias".into()],
            data: data(json!({"statements": 2})),
            exit: ERROR,
            ..Default::default()
        };
        let (code, out, _) = rendered("run", Ok(o), true, "es");
        assert_eq!(code, 2);
        let v = json_of(&out);
        assert_eq!(v["ok"], false);
        assert_eq!(v["exit"], 2);
        assert_eq!(v["statements"], 2);
        // Human: its summary goes to stderr.
        let o = Outcome {
            lines: vec!["2 sentencias".into()],
            exit: ERROR,
            ..Default::default()
        };
        let (code, out, err) = rendered("run", Ok(o), false, "es");
        assert_eq!((code, out.as_str()), (2, ""));
        assert_eq!(err, "2 sentencias\n");
    }

    #[tokio::test]
    async fn version_and_later() {
        let state = AppState::new(dbine_core::StateStore::open_in_memory().unwrap());
        let sink = || -> DataOut { Box::new(std::io::sink()) };
        let o = execute(&state, Command::Version, sink()).await.unwrap();
        assert_eq!(
            o.lines,
            vec![format!("dbine {}", env!("CARGO_PKG_VERSION"))]
        );
        let e = execute(&state, Command::Later { name: "datagen" }, sink())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("datagen"), "{e}");
        let o = execute(&state, Command::Help { topic: None }, sink())
            .await
            .unwrap();
        assert!(o.lines.iter().any(|l| l.contains("Próximamente")));
    }

    #[test]
    fn windows_shim_runs_the_app_and_returns_its_code() {
        let shim = include_str!("../../windows/dbine.cmd");
        assert!(shim.contains("\"%~dp0..\\dbine.exe\" %*"), "{shim}");
        assert!(shim.contains("exit /b %ERRORLEVEL%"), "{shim}");
    }

    #[test]
    fn windows_bundle_installs_the_shim() {
        let conf: Value =
            serde_json::from_str(include_str!("../../tauri.windows.conf.json")).unwrap();
        assert_eq!(
            conf["bundle"]["resources"]["windows/dbine.cmd"],
            "bin/dbine.cmd"
        );
        assert_eq!(
            conf["bundle"]["windows"]["nsis"]["installerHooks"],
            "windows/installer-hooks.nsh"
        );
        // The main config adds no resources the merge would replace.
        let main: Value = serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert!(main["bundle"]["resources"].is_null());
        // The MSI puts the shim's folder on the PATH too.
        let wix = &conf["bundle"]["windows"]["wix"];
        assert_eq!(
            wix["fragmentPaths"],
            serde_json::json!(["windows/cli-path.wxs"])
        );
        assert_eq!(wix["componentRefs"], serde_json::json!(["DbineCliPath"]));
        let fragment = include_str!("../../windows/cli-path.wxs");
        for needle in [
            r#"<Component Id="DbineCliPath""#,
            r#"<DirectoryRef Id="INSTALLDIR">"#,
            r#"Name="PATH" Value="[INSTALLDIR]bin" Part="last" Action="set""#,
            r#"Permanent="no""#,
        ] {
            assert!(fragment.contains(needle), "{needle}");
        }
    }

    #[test]
    fn windows_installer_hooks_guard_the_path_length() {
        let hooks = include_str!("../../windows/installer-hooks.nsh");
        for needle in [
            "NSIS_MAX_STRLEN",
            "$INSTDIR\\bin",
            "DBINE_ADD_CLI_PATH",
            "DBINE_REMOVE_CLI_PATH",
        ] {
            assert!(hooks.contains(needle), "{needle}");
        }
        let hook = |name: &str| {
            let start = hooks.find(&format!("!macro {name}")).unwrap();
            let end = start + hooks[start..].find("!macroend").unwrap();
            &hooks[start..end]
        };
        let install = hook("NSIS_HOOK_POSTINSTALL");
        assert!(
            install.contains("DBINE_OPEN_WITH \"csv\"") && install.contains("DBINE_ADD_CLI_PATH")
        );
        let uninstall = hook("NSIS_HOOK_POSTUNINSTALL");
        assert!(
            uninstall.contains("DBINE_NOT_OPEN_WITH \"csv\"")
                && uninstall.contains("DBINE_REMOVE_CLI_PATH")
        );
        // Removing checks only what removing needs (the PATH and two ";"),
        // not the room an added folder would take.
        let remove = hook("DBINE_REMOVE_CLI_PATH");
        assert!(
            remove.contains("IntOp $1 $1 + 2") && !remove.contains("StrLen $2"),
            "{remove}"
        );
        let add = hook("DBINE_ADD_CLI_PATH");
        assert!(add.contains(r#"StrLen $2 "$INSTDIR\bin""#), "{add}");
        // Every way of writing the folder counts: variables, case, a trailing "\".
        let filter = hook("DBINE_PATH_WITHOUT_CLI");
        assert!(filter.contains("ExpandEnvStrings") && filter.contains(r#"${If} $7 != "\""#));
    }

    #[test]
    fn dirs_follow_the_instance_identifier() {
        assert!(dirs("io.addlayer.dbine.e2etest")
            .unwrap()
            .0
            .ends_with("io.addlayer.dbine.e2etest"));
        assert_eq!(
            dirs(crate::identifier::NEW_ID),
            crate::identifier::state_dirs_now()
        );
    }
}
