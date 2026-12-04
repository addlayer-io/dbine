//! `dbine docs`: a database's data dictionary in HTML or Markdown, in the
//! UI language (the dialog's and the scheduled step's code:
//! `commands::dbdocs::document`).

use super::args::DocsCmd;
use super::labels::{labels, Section};
use super::{connections, plural, Outcome};
use crate::commands::dbdocs::{document, with_extension};
use crate::dbdocs::{DocFormat, DocOptions};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use std::path::{Path, PathBuf};

/// A file name from a database or connection name: what a file system
/// refuses becomes `_`.
fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    if safe.trim().is_empty() {
        "base".into()
    } else {
        safe
    }
}

/// Markdown for `.md` / `.markdown`, else HTML.
fn format_of(out: &str) -> DocFormat {
    let ext = Path::new(out)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md" | "markdown") => DocFormat::Markdown,
        _ => DocFormat::Html,
    }
}

pub(crate) async fn run(state: &AppState, cmd: DocsCmd) -> CommandResult<Outcome> {
    let conn = connections::resolve(&state.store, &cmd.connection)?;
    connections::ready(state, std::slice::from_ref(&conn.id)).await?;
    let format = cmd.format.unwrap_or_else(|| format_of(&cmd.out));
    let out = Path::new(&cmd.out);
    let path: PathBuf = if out.is_dir() {
        let name = if cmd.database.is_empty() {
            &conn.name
        } else {
            &cmd.database
        };
        out.join(format!("{}.{}", file_name(name), format.extension()))
    } else {
        with_extension(out, format)
    };
    let opts = DocOptions {
        format,
        schemas: cmd.schemas.clone(),
        labels: labels(&crate::tasks::i18n::ui_language(state), Section::DbDocs),
        ..Default::default()
    };
    let built = document(
        state,
        "cli:docs",
        &conn.id,
        &cmd.database,
        &opts,
        &|_, _, _| {},
    )
    .await?;
    std::fs::write(&path, &built.text).map_err(|e| {
        CommandError::Internal(format!("no se pudo escribir {}: {e}", path.display()))
    })?;
    let shown = path.to_string_lossy().into_owned();
    let mut o = Outcome {
        lines: vec![format!(
            "{} y {} documentados en {}",
            plural(built.tables as u64, "tabla", "tablas"),
            plural(built.objects as u64, "objeto", "objetos"),
            shown
        )],
        warnings: built.notes.clone(),
        ..Default::default()
    };
    o.data.insert("path".into(), shown.into());
    o.data.insert("tables".into(), built.tables.into());
    o.data.insert("objects".into(), built.objects.into());
    o.data.insert("notes".into(), built.notes.into());
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{cli, json_of, world, World};
    use serde_json::json;

    fn w(name: &str, conn_name: &str) -> World {
        world(
            name,
            &[(
                "v",
                conn_name,
                "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT); CREATE VIEW names AS SELECT name FROM people;",
                &[],
            )],
        )
    }

    #[test]
    fn cli_docs_in_the_ui_language() {
        let w = w("docs-lang", "v");
        for (lang, title) in [("en", "Data dictionary"), ("es", "Diccionario de datos")] {
            w.state
                .store
                .set_setting("ui.language", Some(&json!(lang)))
                .unwrap();
            let path = w.dir.join(format!("d-{lang}.html"));
            let (code, out, err, _) = cli(
                &w.state,
                &[
                    "docs",
                    "--connection",
                    "v",
                    "--out",
                    path.to_str().unwrap(),
                    "--json",
                ],
            );
            assert_eq!(code, 0, "{out}{err}");
            let j = json_of(&out);
            assert_eq!(j["tables"], 1);
            assert_eq!(j["path"], path.to_str().unwrap());
            let text = std::fs::read_to_string(&path).unwrap();
            assert!(text.contains(title), "{lang}");
        }
    }

    #[test]
    fn cli_docs_into_a_folder() {
        let w = w("docs-folder", "a/b");
        let dir = w.dir.join("salida");
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap();
        let (code, _, err, _) = cli(&w.state, &["docs", "--connection", "a/b", "--out", d]);
        assert_eq!(code, 0, "{err}");
        assert!(dir.join("a_b.html").is_file());
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "docs",
                "--connection",
                "a/b",
                "--database",
                "main",
                "--out",
                d,
            ],
        );
        assert_eq!(code, 0, "{err}");
        assert!(dir.join("main.html").is_file());
    }

    #[test]
    fn cli_docs_markdown_by_extension() {
        let w = w("docs-md", "v");
        let path = w.dir.join("d.md");
        let (code, out, err, _) = cli(
            &w.state,
            &["docs", "--connection", "v", "--out", path.to_str().unwrap()],
        );
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("documentados en"), "{out}");
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("# "));
        // No extension: HTML, with its extension added.
        let bare = w.dir.join("d");
        let (code, _, _, _) = cli(
            &w.state,
            &["docs", "--connection", "v", "--out", bare.to_str().unwrap()],
        );
        assert_eq!(code, 0);
        assert!(w.dir.join("d.html").is_file());
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "docs",
                "--connection",
                "v",
                "--out",
                bare.to_str().unwrap(),
                "--format",
                "markdown",
            ],
        );
        assert_eq!(code, 0);
        assert!(w.dir.join("d.md").is_file());
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(
            super::file_name("a/b\\c:d*e?f\"g<h>i|j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(super::file_name("  "), "base");
    }
}
