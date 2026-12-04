//! The `dbine` command on the shell's path, macOS: Settings › General links
//! `/usr/local/bin/dbine` to this copy's executable, after a confirmation.
//! It never replaces another program there; when the folder isn't writable,
//! macOS asks for an administrator (AppleScript's `with administrator
//! privileges`). On Windows the installer adds the command to the PATH, and
//! the Linux packages install `/usr/bin/dbine` (docs/cli.md).

use crate::error::{CommandError, CommandResult};
use serde::Serialize;
use std::io;
use std::path::{Path, PathBuf};

pub const LINK: &str = "/usr/local/bin/dbine";

/// What is at the link.
#[derive(Serialize, Debug, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Missing,
    /// A link to this copy.
    Current,
    /// A link to another copy of DBine (an older one, moved).
    OtherCopy,
    /// Anything else: never replaced.
    Foreign,
}

#[derive(Serialize)]
pub struct CliCommandStatus {
    pub supported: bool,
    pub link: String,
    pub app: String,
    pub state: LinkState,
    /// Why this copy can't be linked.
    pub blocked: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Link,
    Unlink,
}

/// `…/X.app/Contents/MacOS/dbine`: the executable of a DBine app bundle.
fn in_app_bundle(p: &Path) -> bool {
    let names: Vec<String> = p
        .components()
        .rev()
        .take(4)
        .filter_map(|c| c.as_os_str().to_str())
        .map(str::to_ascii_lowercase)
        .collect();
    match names.as_slice() {
        [exe, macos, contents, app] => {
            exe == "dbine"
                && macos == "macos"
                && contents == "contents"
                && app.len() > 4
                && app.ends_with(".app")
        }
        _ => false,
    }
}

/// Current: a link to `app`. OtherCopy: a link to any app bundle's `dbine`.
/// Foreign: anything else there.
pub(crate) fn link_state(link: &Path, app: &Path) -> LinkState {
    let Ok(meta) = std::fs::symlink_metadata(link) else {
        return LinkState::Missing;
    };
    if !meta.file_type().is_symlink() {
        return LinkState::Foreign;
    }
    match std::fs::read_link(link) {
        Ok(target) if target == app => LinkState::Current,
        Ok(target) if in_app_bundle(&target) => LinkState::OtherCopy,
        _ => LinkState::Foreign,
    }
}

/// Why this copy can't be linked: a test build (another identifier: its
/// link would replace the app's), a disk image (`/Volumes/`), a copy macOS
/// moved to a temporary place (App Translocation), a development build (not
/// inside an app bundle), or a path with control characters.
pub(crate) fn blocked(app: &Path, identifier: &str) -> Option<String> {
    if identifier != crate::identifier::NEW_ID {
        return Some(format!(
            "esta es una instancia de prueba de DBine ({identifier}): el comando se instala desde la aplicación"
        ));
    }
    let text = app.to_string_lossy();
    if text.chars().any(char::is_control) {
        return Some(
            "la ruta de esta copia de DBine tiene caracteres de control: movela a Aplicaciones"
                .into(),
        );
    }
    if text.starts_with("/Volumes/") {
        return Some("DBine se está ejecutando desde la imagen de disco: copialo a Aplicaciones y abrilo desde ahí".into());
    }
    if text.contains("/AppTranslocation/") {
        return Some("macOS está ejecutando una copia temporal de DBine: movelo a Aplicaciones y abrilo de nuevo".into());
    }
    if !in_app_bundle(app) {
        return Some(
            "esta es una copia de desarrollo de DBine: el comando se instala desde la aplicación"
                .into(),
        );
    }
    None
}

/// An AppleScript string literal: `"…"`, with `\` and `"` escaped.
pub(crate) fn applescript_literal(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// What the administrator's shell does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Make the link where there's nothing: `ln -s` without `-f`, so what
    /// appeared there meanwhile is never replaced.
    Create,
    /// Replace a link to another copy of DBine.
    Replace,
    /// Remove a link to a copy of DBine.
    Remove,
}

/// The marker the shell prints when the link changed since it was checked.
const CHANGED: &str = "DBINE_LINK_CHANGED";

/// The shell command of a step; `{app}`, `{link}` and `{dir}` stand for
/// those paths, quoted. A replace or a remove checks again, as root, that
/// the path is still a link to a DBine app bundle's executable, and stops
/// otherwise.
fn shell_template(step: Step) -> String {
    let guarded = |then: &str| {
        format!(
            "if [ -L {{link}} ]; then case \"$(/usr/bin/readlink {{link}})\" in *.app/Contents/MacOS/dbine) {then} ;; *) echo {CHANGED} >&2; exit 3 ;; esac; else echo {CHANGED} >&2; exit 3; fi"
        )
    };
    match step {
        Step::Create => "/bin/mkdir -p {dir} && /bin/ln -s {app} {link}".to_string(),
        Step::Replace => guarded("/bin/rm -f {link} && /bin/ln -s {app} {link}"),
        Step::Remove => guarded("/bin/rm -f {link}"),
    }
}

/// The template's literal parts and paths, in order.
fn pieces(step: Step, app: &Path, link: &Path) -> Vec<(bool, String)> {
    let dir = link
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".into());
    let mut out = Vec::new();
    let mut rest = shell_template(step);
    while let Some(at) = rest.find('{') {
        let end = rest[at..]
            .find('}')
            .map(|e| at + e)
            .unwrap_or(rest.len() - 1);
        out.push((false, rest[..at].to_string()));
        let path = match &rest[at + 1..end] {
            "app" => app.to_string_lossy().into_owned(),
            "link" => link.to_string_lossy().into_owned(),
            _ => dir.clone(),
        };
        out.push((true, path));
        rest = rest[end + 1..].to_string();
    }
    out.push((false, rest));
    out.retain(|(path, s)| *path || !s.is_empty());
    out
}

/// A path as one shell word, as AppleScript's `quoted form of` writes it
/// (for the tests, which run the shell commands as this user).
#[cfg(test)]
pub(crate) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The shell command a step runs, with its paths quoted.
#[cfg(test)]
pub(crate) fn shell_script(step: Step, app: &Path, link: &Path) -> String {
    pieces(step, app, link)
        .into_iter()
        .map(|(path, s)| if path { shell_quote(&s) } else { s })
        .collect()
}

/// The AppleScript macOS runs as an administrator: [`shell_script`], with
/// each path reaching the shell only through `quoted form of`.
pub(crate) fn admin_script(step: Step, app: &Path, link: &Path) -> String {
    let parts: Vec<String> = pieces(step, app, link)
        .into_iter()
        .map(|(path, s)| {
            if path {
                format!("quoted form of {}", applescript_literal(&s))
            } else {
                applescript_literal(&s)
            }
        })
        .collect();
    format!(
        "do shell script {} with administrator privileges",
        parts.join(" & ")
    )
}

#[cfg(unix)]
fn symlink(app: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(app, link)
}

#[cfg(not(unix))]
fn symlink(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "symlink"))
}

fn foreign(link: &Path) -> CommandError {
    CommandError::BadRequest(format!(
        "ya hay otro programa en {}: DBine no lo reemplaza",
        link.display()
    ))
}

/// Make or remove the link: directly first; when the folder isn't writable
/// (or doesn't exist), through `admin` with [`admin_script`]. Another
/// program at the link is never touched.
pub(crate) fn apply(
    action: Action,
    app: &Path,
    link: &Path,
    admin: &dyn Fn(&str) -> CommandResult<()>,
) -> CommandResult<()> {
    let step = match (action, link_state(link, app)) {
        (_, LinkState::Foreign) => return Err(foreign(link)),
        (Action::Link, LinkState::Current) | (Action::Unlink, LinkState::Missing) => return Ok(()),
        (Action::Link, LinkState::Missing) => Step::Create,
        (Action::Link, LinkState::OtherCopy) => Step::Replace,
        (Action::Unlink, _) => Step::Remove,
    };
    let direct = match step {
        Step::Create => symlink(app, link),
        Step::Replace => std::fs::remove_file(link).and_then(|_| symlink(app, link)),
        Step::Remove => std::fs::remove_file(link),
    };
    match direct {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
            ) =>
        {
            admin(&admin_script(step, app, link))
        }
        Err(e) => Err(CommandError::Internal(e.to_string())),
    }
}

/// Run an admin script; closing macOS's prompt is `Cancelled`.
fn osascript(script: &str) -> CommandResult<()> {
    let out = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(script)
        .output()
        .map_err(|e| CommandError::Internal(e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    if said.contains("-128") {
        Err(CommandError::Cancelled)
    } else if said.contains(CHANGED) {
        Err(CommandError::BadRequest(format!(
            "{LINK} cambió mientras tanto y ya no es un enlace a DBine: no se tocó"
        )))
    } else {
        Err(CommandError::Internal(said.trim().to_string()))
    }
}

fn app_path() -> CommandResult<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| CommandError::Internal(e.to_string()))?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn status_of(app: &Path, identifier: &str) -> CliCommandStatus {
    let supported = cfg!(target_os = "macos");
    CliCommandStatus {
        supported,
        link: LINK.into(),
        app: app.to_string_lossy().into_owned(),
        state: if supported {
            link_state(Path::new(LINK), app)
        } else {
            LinkState::Missing
        },
        blocked: if supported {
            blocked(app, identifier)
        } else {
            None
        },
    }
}

fn not_here() -> CommandError {
    CommandError::BadRequest("en este sistema el comando dbine se instala con DBine".into())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| CommandError::Internal(e.to_string()))?
}

#[tauri::command]
pub async fn cli_command_status(app: tauri::AppHandle) -> CommandResult<CliCommandStatus> {
    let id = app.config().identifier.clone();
    blocking(move || Ok(status_of(&app_path()?, &id))).await
}

#[tauri::command]
pub async fn cli_command_install(app: tauri::AppHandle) -> CommandResult<CliCommandStatus> {
    if !cfg!(target_os = "macos") {
        return Err(not_here());
    }
    let id = app.config().identifier.clone();
    blocking(move || {
        let exe = app_path()?;
        if let Some(why) = blocked(&exe, &id) {
            return Err(CommandError::BadRequest(why));
        }
        apply(Action::Link, &exe, Path::new(LINK), &osascript)?;
        Ok(status_of(&exe, &id))
    })
    .await
}

#[tauri::command]
pub async fn cli_command_uninstall(app: tauri::AppHandle) -> CommandResult<CliCommandStatus> {
    if !cfg!(target_os = "macos") {
        return Err(not_here());
    }
    let id = app.config().identifier.clone();
    blocking(move || {
        let exe = app_path()?;
        apply(Action::Unlink, &exe, Path::new(LINK), &osascript)?;
        Ok(status_of(&exe, &id))
    })
    .await
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tmp(name: &str) -> Tmp {
        let dir =
            std::env::temp_dir().join(format!("dbine-cli-install-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Tmp(dir)
    }

    const APP: &str = "/Applications/DBine.app/Contents/MacOS/dbine";

    fn no_admin(_: &str) -> CommandResult<()> {
        panic!("no admin")
    }

    #[test]
    fn link_states() {
        let t = tmp("states");
        let link = t.0.join("dbine");
        let app = Path::new(APP);
        assert_eq!(link_state(&link, app), LinkState::Missing);
        symlink(app, &link).unwrap();
        assert_eq!(link_state(&link, app), LinkState::Current);
        std::fs::remove_file(&link).unwrap();
        symlink(
            Path::new("/Applications/Old/DBine.app/Contents/MacOS/dbine"),
            &link,
        )
        .unwrap();
        assert_eq!(link_state(&link, app), LinkState::OtherCopy);
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "#!/bin/sh\n").unwrap();
        assert_eq!(link_state(&link, app), LinkState::Foreign);
        std::fs::remove_file(&link).unwrap();
        symlink(Path::new("/usr/bin/true"), &link).unwrap();
        assert_eq!(link_state(&link, app), LinkState::Foreign);
    }

    #[test]
    fn install_links_directly_when_it_can() {
        let t = tmp("install");
        let link = t.0.join("dbine");
        let app = Path::new(APP);
        apply(Action::Link, app, &link, &no_admin).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
        // Again: nothing to do. Over another copy: replaced.
        apply(Action::Link, app, &link, &no_admin).unwrap();
        std::fs::remove_file(&link).unwrap();
        symlink(
            Path::new("/Applications/Old/DBine.app/Contents/MacOS/dbine"),
            &link,
        )
        .unwrap();
        apply(Action::Link, app, &link, &no_admin).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
    }

    #[test]
    fn install_asks_an_administrator_when_it_must() {
        let t = tmp("admin");
        let link = t.0.join("missing-folder").join("dbine");
        let asked = std::cell::RefCell::new(String::new());
        apply(Action::Link, Path::new(APP), &link, &|s| {
            *asked.borrow_mut() = s.to_string();
            Ok(())
        })
        .unwrap();
        assert!(asked.borrow().contains("with administrator privileges"));
    }

    #[test]
    fn install_never_replaces_a_foreign_program() {
        let t = tmp("foreign");
        let link = t.0.join("dbine");
        std::fs::write(&link, "#!/bin/sh").unwrap();
        let e = apply(Action::Link, Path::new(APP), &link, &no_admin).unwrap_err();
        assert!(e.to_string().contains("no lo reemplaza"), "{e}");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "#!/bin/sh");
    }

    #[test]
    fn uninstall_removes_only_dbine_links() {
        let t = tmp("uninstall");
        let link = t.0.join("dbine");
        let app = Path::new(APP);
        symlink(app, &link).unwrap();
        apply(Action::Unlink, app, &link, &no_admin).unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
        // Missing: nothing to do.
        apply(Action::Unlink, app, &link, &no_admin).unwrap();
        std::fs::write(&link, "#!/bin/sh").unwrap();
        assert!(apply(Action::Unlink, app, &link, &no_admin).is_err());
        assert!(link.is_file());
    }

    #[test]
    fn admin_script_escapes_the_path() {
        let app = Path::new(r#"/Users/a "b"\c';$(touch x)/DBine.app/Contents/MacOS/dbine"#);
        assert_eq!(
            admin_script(Step::Create, app, Path::new(LINK)),
            r#"do shell script "/bin/mkdir -p " & quoted form of "/usr/local/bin" & " && /bin/ln -s " & quoted form of "/Users/a \"b\"\\c';$(touch x)/DBine.app/Contents/MacOS/dbine" & " " & quoted form of "/usr/local/bin/dbine" with administrator privileges"#
        );
        assert_eq!(
            admin_script(Step::Remove, app, Path::new(LINK)),
            r#"do shell script "if [ -L " & quoted form of "/usr/local/bin/dbine" & " ]; then case \"$(/usr/bin/readlink " & quoted form of "/usr/local/bin/dbine" & ")\" in *.app/Contents/MacOS/dbine) /bin/rm -f " & quoted form of "/usr/local/bin/dbine" & " ;; *) echo DBINE_LINK_CHANGED >&2; exit 3 ;; esac; else echo DBINE_LINK_CHANGED >&2; exit 3; fi" with administrator privileges"#
        );
        assert_eq!(applescript_literal(r#"a"b\c"#), r#""a\"b\\c""#);
        // Never `ln -f`: what appears at the link meanwhile isn't replaced.
        for step in [Step::Create, Step::Replace, Step::Remove] {
            assert!(
                !admin_script(step, app, Path::new(LINK)).contains("-sf"),
                "{step:?}"
            );
        }
    }

    /// The administrator's shell commands, run here (as this user) on a
    /// folder of their own.
    fn sh(step: Step, app: &Path, link: &Path) -> (i32, String) {
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(shell_script(step, app, link))
            .output()
            .unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    #[test]
    fn the_shell_checks_the_link_again_before_touching_it() {
        let t = tmp("shell");
        let link = t.0.join("bin").join("dbine");
        let app = Path::new(APP);
        // Create: the folder made, the link made; never over what's there.
        assert_eq!(sh(Step::Create, app, &link).0, 0);
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
        std::fs::remove_file(&link).unwrap();
        std::fs::write(&link, "#!/bin/sh").unwrap();
        assert_ne!(sh(Step::Create, app, &link).0, 0);
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "#!/bin/sh");
        // Replace or remove: only a link to a DBine app bundle.
        let (code, said) = sh(Step::Replace, app, &link);
        assert_eq!(code, 3);
        assert!(said.contains(CHANGED), "{said}");
        assert_eq!(sh(Step::Remove, app, &link).0, 3);
        assert!(link.is_file(), "a program there stays");
        std::fs::remove_file(&link).unwrap();
        symlink(Path::new("/usr/bin/true"), &link).unwrap();
        assert_eq!(sh(Step::Replace, app, &link).0, 3);
        assert_eq!(sh(Step::Remove, app, &link).0, 3);
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("/usr/bin/true")
        );
        std::fs::remove_file(&link).unwrap();
        symlink(
            Path::new("/Applications/Old/DBine.app/Contents/MacOS/dbine"),
            &link,
        )
        .unwrap();
        assert_eq!(sh(Step::Replace, app, &link).0, 0);
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
        assert_eq!(sh(Step::Remove, app, &link).0, 0);
        assert!(std::fs::symlink_metadata(&link).is_err());
    }

    #[test]
    fn the_shell_takes_any_path_as_one_word() {
        let t = tmp("quoting");
        let app = Path::new(r#"/Users/a "b"\c';$(touch x)/DBine.app/Contents/MacOS/dbine"#);
        let link = t.0.join("d i r").join("db;ine");
        let (code, said) = std::process::Command::new("/bin/sh")
            .current_dir(&t.0)
            .arg("-c")
            .arg(shell_script(Step::Create, app, &link))
            .output()
            .map(|o| {
                (
                    o.status.code(),
                    String::from_utf8_lossy(&o.stderr).into_owned(),
                )
            })
            .unwrap();
        assert_eq!(code, Some(0), "{said}");
        assert_eq!(std::fs::read_link(&link).unwrap(), app);
        assert!(!t.0.join("x").exists(), "nothing ran from the path");
    }

    #[test]
    fn blocked_copies() {
        let id = crate::identifier::NEW_ID;
        for p in [
            "/Volumes/DBine/DBine.app/Contents/MacOS/dbine",
            "/private/var/folders/x/AppTranslocation/1/d/DBine.app/Contents/MacOS/dbine",
            "/w/target/debug/dbine",
            "/Applications/DB\nine.app/Contents/MacOS/dbine",
        ] {
            assert!(blocked(Path::new(p), id).is_some(), "{p:?}");
        }
        assert_eq!(blocked(Path::new(APP), id), None);
        assert_eq!(
            blocked(
                Path::new("/Users/ana/Applications/DBine.app/Contents/MacOS/dbine"),
                id
            ),
            None
        );
        // A test build would replace the app's link.
        let why = blocked(Path::new(APP), "io.addlayer.dbine.e2etest").unwrap();
        assert!(why.contains("instancia de prueba"), "{why}");
    }
}
