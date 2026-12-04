//! `dbine snapshot`: a database's schema saved as a `.dbine-schema.json`
//! snapshot, schema only (no data), with the Compare view's and the
//! scheduled step's code (`commands::compare_sources::save_snapshot`).

use super::args::SnapshotCmd;
use super::{connections, Outcome};
use crate::commands::compare_sources::{save_snapshot, SnapshotSaveArgs, SnapshotSource};
use crate::error::CommandResult;
use crate::state::AppState;

pub(crate) async fn run(state: &AppState, cmd: SnapshotCmd) -> CommandResult<Outcome> {
    let conn = connections::resolve(&state.store, &cmd.connection)?;
    connections::ready(state, std::slice::from_ref(&conn.id)).await?;
    let saved = save_snapshot(
        state,
        SnapshotSaveArgs {
            path: cmd.out,
            source: SnapshotSource::Live {
                connection_id: conn.id,
                database: cmd.database,
                schemas: cmd.schemas,
            },
        },
    )
    .await?;
    let mut o = Outcome {
        lines: vec![format!(
            "Snapshot del esquema guardado en {} (tablas: {}, objetos: {}).",
            saved.path, saved.tables, saved.objects
        )],
        // The snapshot's own: what it couldn't read.
        warnings: saved.warnings,
        ..Default::default()
    };
    o.data.insert("path".into(), saved.path.into());
    o.data.insert("tables".into(), saved.tables.into());
    o.data.insert("objects".into(), saved.objects.into());
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{cli, json_of, world, World};
    use dbine_schema::snapshot::Snapshot;

    fn w(name: &str) -> World {
        world(
            name,
            &[(
                "v",
                "ventas",
                "CREATE TABLE people (id INTEGER PRIMARY KEY, name TEXT); INSERT INTO people (name) VALUES ('ana'), ('beto');",
                &[],
            )],
        )
    }

    #[test]
    fn cli_snapshot_writes_a_readable_snapshot() {
        let w = w("snapshot-file");
        let out = w.dir.join("esperado");
        let (code, stdout, err, _) = cli(
            &w.state,
            &[
                "snapshot",
                "--connection",
                "ventas",
                "--out",
                out.to_str().unwrap(),
                "--json",
            ],
        );
        assert_eq!(code, 0, "{stdout}{err}");
        let p = w.dir.join("esperado.dbine-schema.json");
        assert!(p.is_file());
        let snap = Snapshot::read(&p).unwrap();
        assert_eq!(snap.model.tables.len(), 1);
        let j = json_of(&stdout);
        assert_eq!(j["tables"], 1);
        assert_eq!(j["path"], p.to_str().unwrap());
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(
            !text.contains("ana") && !text.contains("beto"),
            "schema only"
        );
        // Human: where it went.
        let (code, stdout, _, _) = cli(
            &w.state,
            &[
                "snapshot",
                "--connection",
                "v",
                "--out",
                p.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0);
        assert!(
            stdout.starts_with("Snapshot del esquema guardado en "),
            "{stdout}"
        );
    }

    #[test]
    fn cli_snapshot_without_schemas_takes_all() {
        let w = w("snapshot-all");
        let p = w.dir.join("todo.dbine-schema.json");
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "snapshot",
                "--connection",
                "v",
                "--out",
                p.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 0, "{err}");
        let snap = Snapshot::read(&p).unwrap();
        assert!(snap.scope.is_all());
        assert!(snap.schemas.is_empty());
    }

    #[test]
    fn cli_snapshot_of_a_missing_connection_writes_nothing() {
        let w = w("snapshot-missing");
        let p = w.dir.join("x.dbine-schema.json");
        let (code, _, err, _) = cli(
            &w.state,
            &[
                "snapshot",
                "--connection",
                "nada",
                "--out",
                p.to_str().unwrap(),
            ],
        );
        assert_eq!(code, 2);
        assert!(err.contains("no existe"), "{err}");
        assert!(!p.exists());
    }
}
