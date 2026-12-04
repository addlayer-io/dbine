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

/// Why this copy can't be linked: a disk image (`/Volumes/`), a copy macOS
/// moved to a temporary place (App Translocation), a development build (not
/// inside an app bundle), or a path with control characters.
pub(crate) fn blocked(app: &Path) -> Option<String> {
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

/// The script macOS runs as an administrator. The paths reach the shell
/// only through `quoted form of`.
pub(crate) fn admin_script(action: Action, app: &Path, link: &Path) -> String {
    let app = applescript_literal(&app.to_string_lossy());
    let link = applescript_literal(&link.to_string_lossy());
    match action {
        Action::Link => format!(
            "do shell script \"/bin/mkdir -p /usr/local/bin && /bin/ln -sfn \" & quoted form of {app} & \" \" & quoted form of {link} with administrator privileges"
        ),
        Action::Unlink => format!(
            "do shell script \"/bin/rm -f \" & quoted form of {link} with administrator privileges"
        ),
    }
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
    let state = link_state(link, app);
    let direct = match (action, state) {
        (_, LinkState::Foreign) => return Err(foreign(link)),
        (Action::Link, LinkState::Current) | (Action::Unlink, LinkState::Missing) => return Ok(()),
        (Action::Link, LinkState::Missing) => symlink(app, link),
        (Action::Link, LinkState::OtherCopy) => {
            std::fs::remove_file(link).and_then(|_| symlink(app, link))
        }
        (Action::Unlink, _) => std::fs::remove_file(link),
    };
    match direct {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
            ) =>
        {
            admin(&admin_script(action, app, link))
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
    } else {
        Err(CommandError::Internal(said.trim().to_string()))
    }
}

fn app_path() -> CommandResult<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| CommandError::Internal(e.to_string()))?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

fn status_of(app: &Path) -> CliCommandStatus {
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
        blocked: if supported { blocked(app) } else { None },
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
pub async fn cli_command_status() -> CommandResult<CliCommandStatus> {
    blocking(|| Ok(status_of(&app_path()?))).await
}

#[tauri::command]
pub async fn cli_command_install() -> CommandResult<CliCommandStatus> {
    if !cfg!(target_os = "macos") {
        return Err(not_here());
    }
    blocking(|| {
        let app = app_path()?;
        if let Some(why) = blocked(&app) {
            return Err(CommandError::BadRequest(why));
        }
        apply(Action::Link, &app, Path::new(LINK), &osascript)?;
        Ok(status_of(&app))
    })
    .await
}

#[tauri::command]
pub async fn cli_command_uninstall() -> CommandResult<CliCommandStatus> {
    if !cfg!(target_os = "macos") {
        return Err(not_here());
    }
    blocking(|| {
        let app = app_path()?;
        apply(Action::Unlink, &app, Path::new(LINK), &osascript)?;
        Ok(status_of(&app))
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
            admin_script(Action::Link, app, Path::new(LINK)),
            r#"do shell script "/bin/mkdir -p /usr/local/bin && /bin/ln -sfn " & quoted form of "/Users/a \"b\"\\c';$(touch x)/DBine.app/Contents/MacOS/dbine" & " " & quoted form of "/usr/local/bin/dbine" with administrator privileges"#
        );
        assert_eq!(
            admin_script(Action::Unlink, app, Path::new(LINK)),
            r#"do shell script "/bin/rm -f " & quoted form of "/usr/local/bin/dbine" with administrator privileges"#
        );
        assert_eq!(applescript_literal(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn blocked_copies() {
        for p in [
            "/Volumes/DBine/DBine.app/Contents/MacOS/dbine",
            "/private/var/folders/x/AppTranslocation/1/d/DBine.app/Contents/MacOS/dbine",
            "/w/target/debug/dbine",
            "/Applications/DB\nine.app/Contents/MacOS/dbine",
        ] {
            assert!(blocked(Path::new(p)).is_some(), "{p:?}");
        }
        assert_eq!(blocked(Path::new(APP)), None);
        assert_eq!(
            blocked(Path::new(
                "/Users/ana/Applications/DBine.app/Contents/MacOS/dbine"
            )),
            None
        );
    }
}
