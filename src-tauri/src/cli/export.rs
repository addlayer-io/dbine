//! `dbine export`: a query's rows to a file or to stdout, in any of the
//! shared exporter's formats, on a read-only session (the scheduled export
//! step's code: `commands::export::export_unattended`).

use super::args::{format_of_path, ExportCmd, QueryText};
use super::{connections, read_text, DataOut, Outcome};
use crate::commands::export::{export_unattended, ExportDest};
use crate::error::{CommandError, CommandResult};
use crate::state::AppState;
use dbine_core::export::{ExportOptions, Format, SourceStrings};
use std::path::PathBuf;

pub(crate) async fn run(
    state: &AppState,
    cmd: ExportCmd,
    data_out: DataOut,
) -> CommandResult<Outcome> {
    let stdout = cmd.out == "-";
    let format = match cmd.format {
        Some(f) => f,
        None if stdout => Format::Csv,
        None => format_of_path(&cmd.out).ok_or_else(|| {
            CommandError::BadRequest(
                "no se reconoce el formato por la extensión de --out: indicalo con --format (csv, csv-semicolon, csv-excel, tsv, json, jsonl, sql, xlsx o xml)".into(),
            )
        })?,
    };
    if stdout && format == Format::Xlsx {
        return Err(CommandError::BadRequest(
            "Excel necesita un archivo: --out <archivo>.xlsx".into(),
        ));
    }
    let conn = connections::resolve(&state.store, &cmd.connection)?;
    connections::ready(state, std::slice::from_ref(&conn.id)).await?;
    let sql = match &cmd.query {
        QueryText::Inline(q) => q.clone(),
        QueryText::File(f) => read_text(f, "--query")?,
    };
    if sql.trim().is_empty() {
        return Err(CommandError::BadRequest("la consulta está vacía".into()));
    }
    // String literals of an SQL export follow the source engine.
    let source = crate::commands::schema::driver_of(state, &conn.id)
        .map_or(SourceStrings::Unknown, |d| SourceStrings::of(d.as_ref()));
    let options = ExportOptions {
        format,
        source,
        ..Default::default()
    };
    let dest = if stdout {
        ExportDest::Stream(data_out)
    } else {
        ExportDest::File(PathBuf::from(&cmd.out))
    };
    let rows = export_unattended(
        state,
        "cli:export",
        &conn.id,
        &cmd.database,
        &sql,
        0,
        options,
        dest,
    )
    .await?;
    let path = &cmd.out;
    let line = if rows == 1 {
        format!("Se exportó 1 fila a {path}")
    } else {
        format!("Se exportaron {rows} filas a {path}")
    };
    let mut o = Outcome {
        lines: vec![line],
        to_stderr: stdout,
        ..Default::default()
    };
    o.data.insert("rows".into(), rows.into());
    o.data.insert("path".into(), path.as_str().into());
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{cli, json_of, world, World};
    #[cfg(unix)]
    use super::super::INTERRUPTED;

    fn v(name: &str) -> World {
        world(
            name,
            &[(
                "v",
                "v",
                "CREATE TABLE t(a INTEGER); INSERT INTO t VALUES (1), (2), (3);",
                &[],
            )],
        )
    }

    #[test]
    fn cli_export_writes_the_file_and_counts() {
        let w = v("export-file");
        let path = w.dir.join("t.csv");
        let p = path.to_str().unwrap();
        let (code, out, err, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                p,
                "--json",
            ],
        );
        assert_eq!(code, 0, "{out}{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 4);
        let j = json_of(&out);
        assert_eq!(j["rows"], 3);
        assert_eq!(j["path"], p);
        // Human: the count on stdout.
        let (code, out, _, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                p,
            ],
        );
        assert_eq!(code, 0);
        assert!(out.starts_with("Se exportaron 3 filas a "), "{out}");
    }

    #[test]
    fn cli_export_to_stdout_keeps_stdout_for_data() {
        let w = v("export-stdout");
        for json in [true, false] {
            let mut args = vec![
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                "-",
            ];
            if json {
                args.push("--json");
            }
            let (code, out, err, data) = cli(&w.state, &args);
            assert_eq!(code, 0, "{err}");
            assert_eq!(data.text(), "a\n1\n2\n3\n");
            assert_eq!(out, "", "json={json}");
            if json {
                assert_eq!(json_of(&err)["rows"], 3);
            } else {
                assert!(err.contains("Se exportaron 3 filas a -"), "{err}");
            }
        }
        // A query read from a file.
        let q = w.dir.join("q.sql");
        std::fs::write(&q, "SELECT a FROM t WHERE a > 1").unwrap();
        let at = format!("@{}", q.display());
        let (code, out, _, data) = cli(
            &w.state,
            &["export", "--connection", "v", "--query", &at, "--out", "-"],
        );
        assert_eq!((code, out.as_str()), (0, ""));
        assert_eq!(data.text(), "a\n2\n3\n");
        // An error of `--out -` goes to stderr too.
        let (code, out, err, data) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT * FROM missing",
                "--out",
                "-",
                "--json",
            ],
        );
        assert_eq!(code, 2);
        assert_eq!(out, "");
        assert_eq!(data.text(), "");
        assert_eq!(json_of(&err)["ok"], false);
    }

    #[test]
    fn cli_export_failure_leaves_no_file() {
        let w = v("export-fail");
        let path = w.dir.join("x.csv");
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT * FROM missing",
                "--out",
                path.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 2, "{err}");
        assert!(err.starts_with("dbine: "), "{err}");
        assert!(!path.exists());
    }

    /// A failed export leaves the file that was there as it was; one that
    /// works replaces it whole.
    #[test]
    fn cli_export_failure_keeps_the_existing_file() {
        let w = v("export-keep");
        let path = w.dir.join("t.csv");
        std::fs::write(&path, "lo que ya estaba\n").unwrap();
        let p = path.to_str().unwrap();
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT * FROM missing",
                "--out",
                p,
            ],
        );
        assert_eq!(code, 2);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "lo que ya estaba\n"
        );
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                p,
            ],
        );
        assert_eq!(code, 0);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\n1\n2\n3\n");
        // No temporary file left behind.
        let left: Vec<_> = std::fs::read_dir(&w.dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// The file keeps its permissions, a link at --out stays a link (its
    /// target gets the rows), and a new file gets the mode any new file
    /// gets here.
    #[cfg(unix)]
    #[test]
    fn cli_export_keeps_the_files_permissions_and_links() {
        use std::os::unix::fs::PermissionsExt;
        let w = v("export-perms");
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let export = |out: &std::path::Path| {
            cli(
                &w.state,
                &[
                    "export",
                    "--connection",
                    "v",
                    "--query",
                    "SELECT a FROM t",
                    "--out",
                    out.to_str().unwrap(),
                ],
            )
            .0
        };
        let path = w.dir.join("t.csv");
        std::fs::write(&path, "viejo").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(export(&path), 0);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a\n1\n2\n3\n");
        let target = w.dir.join("real.csv");
        std::fs::write(&target, "viejo").unwrap();
        let link = w.dir.join("link.csv");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(export(&link), 0);
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "a\n1\n2\n3\n");
        let probe = w.dir.join("probe");
        std::fs::File::create(&probe).unwrap();
        let fresh = w.dir.join("nuevo.csv");
        assert_eq!(export(&fresh), 0);
        assert_eq!(mode(&fresh), mode(&probe));
        // No temporary file left behind.
        let left: Vec<String> = std::fs::read_dir(&w.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Ctrl+C during an export to a file: exit 130 and no temporary file
    /// left (run in a child test process, which it ends).
    #[cfg(unix)]
    #[test]
    fn cli_export_ctrl_c_removes_the_temporary_file() {
        use std::time::{Duration, Instant};
        if std::env::var("DBINE_CLI_CTRLC_CHILD").is_ok() {
            let w = v("export-ctrlc");
            let out = w.dir.join("big.csv");
            // Rows without end: only Ctrl+C stops it.
            let (code, ..) = cli(
                &w.state,
                &[
                    "export",
                    "--connection",
                    "v",
                    "--query",
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c",
                    "--out",
                    out.to_str().unwrap(),
                ],
            );
            std::process::exit(code);
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cli::export::tests::cli_export_ctrl_c_removes_the_temporary_file",
                "--nocapture",
            ])
            .env("DBINE_CLI_CTRLC_CHILD", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // The child's world (`v`), named after its process.
        let dir = std::env::temp_dir().join(format!("dbine-cli-export-ctrlc-{}", child.id()));
        let temporary = || -> Option<u64> {
            std::fs::read_dir(&dir)
                .ok()?
                .filter_map(Result::ok)
                .find(|e| e.file_name().to_string_lossy().contains(".tmp-"))
                .and_then(|e| e.metadata().ok())
                .map(|m| m.len())
        };
        let start = Instant::now();
        while temporary().unwrap_or(0) < 64 * 1024 && start.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let writing = temporary().is_some();
        let _ = std::process::Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status();
        let mut status = None;
        for _ in 0..600 {
            if let Some(s) = child.try_wait().unwrap() {
                status = Some(s);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if status.is_none() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let left = temporary();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(writing, "the export never started writing");
        assert_eq!(status.and_then(|s| s.code()), Some(INTERRUPTED));
        assert_eq!(left, None, "a temporary file was left");
    }

    #[test]
    fn cli_export_format_from_extension_or_flag() {
        let w = v("export-format");
        let path = w.dir.join("x.jsonl");
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                path.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{err}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3);
        for line in text.lines() {
            assert!(serde_json::from_str::<serde_json::Value>(line)
                .unwrap()
                .is_object());
        }
        let data = w.dir.join("x.data");
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                data.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 2);
        assert!(err.contains("--format"), "{err}");
        assert!(!data.exists());
        // --format wins over the extension.
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                data.to_str().unwrap(),
                "--format",
                "tsv",
            ],
        );
        assert_eq!(code, 0);
        assert_eq!(std::fs::read_to_string(&data).unwrap(), "a\n1\n2\n3\n");
        let (code, _, err, sink) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "SELECT a FROM t",
                "--out",
                "-",
                "--format",
                "xlsx",
            ],
        );
        assert_eq!(code, 2);
        assert!(err.contains("Excel"), "{err}");
        assert_eq!(sink.text(), "");
    }

    #[test]
    fn cli_export_never_writes() {
        let w = v("export-write");
        let path = w.dir.join("x.csv");
        let (code, _, _, _) = cli(
            &w.state,
            &[
                "export",
                "--connection",
                "v",
                "--query",
                "DELETE FROM t",
                "--out",
                path.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 2);
        assert_eq!(w.value("v", "SELECT count(*) FROM t").unwrap(), 3);
    }
}
