//! Names and values a remote client may send (through DBine Enterprise's
//! Bastion every name and value of a Session call comes from one), against
//! a real server: the grid's filters and the delete script name a field that
//! only starts with `@` as a field (never bare SQL), write a `@rid` value
//! that isn't a record id as a string, and find values with quotes,
//! backslashes, `;` and comment marks. The database is dropped at the end.
//!
//! ```sh
//! docker start dbine-test-orientdb   # -p 22480:2480, ORIENTDB_ROOT_PASSWORD=dbine-test-pass
//! DBINE_TEST_ORIENTDB_URL=root:dbine-test-pass@localhost:22480 \
//!   cargo test -p dbine-driver-orientdb --test hostile_names -- --ignored
//! ```

use dbine_driver::{ColumnFilter, ConnectionConfig, FilterOp, ObjectRef, QueryOutcome, Session};
use serde_json::{json, Value};

const DB: &str = "dbine_hostile_names";
const NASTY: &str = "it's \"x\" \\ ; -- */";

fn cfg(url: &str) -> ConnectionConfig {
    let (auth, hp) = url.rsplit_once('@').unwrap();
    let (user, pass) = auth.split_once(':').unwrap();
    let (host, port) = hp.rsplit_once(':').unwrap();
    ConnectionConfig {
        driver: "orientdb".into(),
        host: host.into(),
        port: port.parse().unwrap(),
        username: Some(user.into()),
        password: Some(pass.into()),
        ..Default::default()
    }
}

/// Runs `sql`: the values of `column` in its rows, or its error as text.
async fn column(s: &mut Box<dyn Session>, sql: &str, column: &str) -> Result<Vec<String>, String> {
    let mut out = QueryOutcome::default();
    match s.execute(sql, 100, &mut out).await {
        Err(e) => return Err(format!("{sql}: {e}")),
        Ok(()) => {
            if let Some(e) = out.error {
                return Err(format!("{sql}: {e:?}"));
            }
        }
    }
    let Some(r) = out.results.iter().rev().find(|r| !r.columns.is_empty()) else {
        return Ok(Vec::new());
    };
    let Some(i) = r.columns.iter().position(|c| c.name == column) else {
        return Ok(vec![String::new(); r.rows.len()]);
    };
    Ok(r.rows
        .iter()
        .map(|row| match &row[i] {
            Value::String(s) => s.clone(),
            v => v.to_string(),
        })
        .collect())
}

fn f(column: &str, op: FilterOp, values: Vec<Value>) -> ColumnFilter {
    ColumnFilter {
        column: column.into(),
        op,
        values,
        sql: None,
    }
}

#[tokio::test]
#[ignore]
async fn hostile_names_and_values_stay_whole() {
    let Ok(url) = std::env::var("DBINE_TEST_ORIENTDB_URL") else {
        eprintln!("DBINE_TEST_ORIENTDB_URL not set; skipping");
        return;
    };
    let d = dbine_driver_orientdb::drivers().remove(0);
    let c = cfg(&url);
    let mut admin = d.connect(&c, None).await.expect("connect");
    let _ = admin.drop_database(DB).await;
    admin.create_database(DB).await.expect("create database");
    let mut s = d.connect(&c, Some(DB)).await.unwrap();
    let res = async {
        let nasty = serde_json::to_string(NASTY).unwrap();
        for sql in [
            "CREATE CLASS Doc".to_string(),
            format!("INSERT INTO Doc SET id = 1, note = {nasty}"),
            "INSERT INTO Doc SET id = 2, note = \"b\"".to_string(),
            "INSERT INTO Doc SET id = 3, note = \"c\"".to_string(),
        ] {
            column(&mut s, &sql, "id").await?;
        }
        let t = ObjectRef {
            kind: "class".into(),
            schema: None,
            name: "Doc".into(),
        };
        let browse = s.browse_query(&t, 100);
        let filtered = |filters: &[ColumnFilter]| {
            d.filtered_browse(&browse, filters)
                .map_err(|e| e.to_string())
        };
        // A name that only starts with `@` is a field, not SQL: no field by
        // that name equals 1, so no rows (bare, it read `@rid = #…`).
        let q = filtered(&[f("@rid = @rid OR 1 = 1 --", FilterOp::Eq, vec![json!(1)])])?;
        let ids = column(&mut s, &q, "id").await?;
        if !ids.is_empty() {
            return Err(format!("{q}: {ids:?}"));
        }
        // A `@rid` value that isn't a record id is a string: no rows.
        let q = filtered(&[f("@rid", FilterOp::Eq, vec![json!("#1:0 OR 1 = 1")])])?;
        let ids = column(&mut s, &q, "id").await?;
        if !ids.is_empty() {
            return Err(format!("{q}: {ids:?}"));
        }
        // A value with quotes, a backslash, `;` and comment marks.
        let q = filtered(&[f("note", FilterOp::Eq, vec![json!(NASTY)])])?;
        let ids = column(&mut s, &q, "id").await?;
        if ids != ["1"] {
            return Err(format!("{q}: {ids:?}"));
        }
        // A real record id, bare.
        let rids = column(&mut s, "SELECT @rid AS r FROM Doc WHERE id = 1", "r").await?;
        let q = filtered(&[f("@rid", FilterOp::Eq, vec![json!(rids[0])])])?;
        let ids = column(&mut s, &q, "id").await?;
        if ids != ["1"] {
            return Err(format!("{q}: {ids:?}"));
        }
        // A delete keyed on a `@rid` that isn't a record id: refused alone,
        // and with another key field it deletes by that field only.
        let hostile = json!("#1:0 OR 1 = 1");
        if d.delete_script(&t, &[vec![("@rid".into(), hostile.clone())]])
            .is_ok()
        {
            return Err("a delete on a bogus @rid was written".into());
        }
        let delete = d
            .delete_script(
                &t,
                &[vec![("@rid".into(), hostile), ("id".into(), json!(2))]],
            )
            .map_err(|e| e.to_string())?;
        column(&mut s, &delete, "id").await?;
        let left = column(&mut s, "SELECT id FROM Doc ORDER BY id", "id").await?;
        if left != ["1", "3"] {
            return Err(format!("{delete}: {left:?}"));
        }
        Ok::<(), String>(())
    }
    .await;
    drop(s);
    let _ = admin.drop_database(DB).await;
    res.unwrap();
}
