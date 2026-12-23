//! The delete preview's pieces without a server: the rules, the `WHERE` of
//! the driver's `DELETE`, the count statements and the walk over a fake
//! counter. The live round trips are in `delete_preview_live_tests.rs`.

use super::*;
use dbine_driver::{ColumnDef, KeyDef};
use std::collections::HashMap;

fn table(schema: Option<&str>, name: &str, fks: Vec<ForeignKeyDef>) -> TableSchema {
    TableSchema {
        kind: "table".into(),
        schema: schema.map(str::to_string),
        name: name.into(),
        columns: vec![ColumnDef {
            name: "id".into(),
            data_type: "int".into(),
            ..Default::default()
        }],
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["id".into()],
        }),
        foreign_keys: fks,
        ..Default::default()
    }
}

fn fk(name: &str, col: &str, to: &str, rule: Option<&str>) -> ForeignKeyDef {
    ForeignKeyDef {
        name: Some(name.into()),
        columns: vec![col.into()],
        ref_schema: None,
        ref_table: to.into(),
        ref_columns: vec!["id".into()],
        on_delete: rule.map(str::to_string),
        on_update: None,
    }
}

/// Counts by the counted table (`FROM <name> t<n>` right after `COUNT(*)`),
/// recording every statement.
#[derive(Default)]
struct Fake {
    rows: HashMap<String, u64>,
    fail: Option<String>,
    every: Option<u64>,
    seen: Vec<String>,
}

#[async_trait]
impl Counter for Fake {
    async fn count(&mut self, sql: &str) -> Counted {
        self.seen.push(sql.to_string());
        let rest = sql.strip_prefix("SELECT COUNT(*) FROM ").expect(sql);
        let name = &rest[..rest.find(" t").expect(sql)];
        if self.fail.as_deref() == Some(name) {
            return Counted::Failed("permission denied".into());
        }
        Counted::Rows(
            self.every
                .unwrap_or_else(|| *self.rows.get(name).unwrap_or(&0)),
        )
    }
}

fn plan(n: usize) -> Plan {
    Plan {
        quote: Quote::Double,
        wheres: (1..=n).map(|i| format!("\"id\" = {i}")).collect(),
    }
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

/// orders ← order_items (CASCADE) ← item_notes (CASCADE), item_locks (NO ACTION);
/// orders ← shipments (SET NULL), invoices (no rule), returns (SET DEFAULT).
fn shop() -> Vec<TableSchema> {
    vec![
        table(None, "orders", vec![]),
        table(
            None,
            "order_items",
            vec![fk("fk_items", "order_id", "orders", Some("CASCADE"))],
        ),
        table(
            None,
            "shipments",
            vec![fk("fk_ship", "order_id", "orders", Some("SET NULL"))],
        ),
        table(
            None,
            "invoices",
            vec![fk("fk_inv", "order_id", "orders", None)],
        ),
        table(
            None,
            "returns",
            vec![fk("fk_ret", "order_id", "orders", Some("SET_DEFAULT"))],
        ),
        table(
            None,
            "item_notes",
            vec![fk("fk_notes", "item_id", "order_items", Some("cascade"))],
        ),
        table(
            None,
            "item_locks",
            vec![fk("fk_locks", "item_id", "order_items", Some("NO ACTION"))],
        ),
    ]
}

#[test]
fn rules_read_as_actions_however_the_engine_spells_them() {
    for (rule, action) in [
        (Some("CASCADE"), DeleteAction::Cascade),
        (Some("cascade"), DeleteAction::Cascade),
        (Some("SET NULL"), DeleteAction::SetNull),
        (Some("SET_NULL"), DeleteAction::SetNull),
        (Some("set  default"), DeleteAction::SetDefault),
        (Some("SET_DEFAULT"), DeleteAction::SetDefault),
        (Some("NO ACTION"), DeleteAction::Block),
        (Some("NO_ACTION"), DeleteAction::Block),
        (Some("RESTRICT"), DeleteAction::Block),
        (Some(""), DeleteAction::Block),
        (None, DeleteAction::Block),
    ] {
        assert_eq!(action_of(rule), action, "{rule:?}");
    }
}

#[test]
fn the_where_is_read_by_tokens_not_by_text() {
    let d = ScriptDialect::default();
    assert_eq!(
        where_of("DELETE FROM \"public\".\"orders\" WHERE \"id\" = 7;", &d).as_deref(),
        Some("\"id\" = 7")
    );
    // A table called "where" and a value that says WHERE.
    assert_eq!(
        where_of("DELETE FROM \"where\" WHERE \"n\" = 'a WHERE b;';", &d).as_deref(),
        Some("\"n\" = 'a WHERE b;'")
    );
    assert_eq!(
        where_of(
            "DELETE FROM [dbo].[t] WHERE [code] = N'x' AND [id] IS NULL;",
            &ScriptDialect::tsql()
        )
        .as_deref(),
        Some("[code] = N'x' AND [id] IS NULL")
    );
    assert_eq!(where_of("DELETE FROM t;", &d), None);
    assert_eq!(where_of("", &d), None);
}

#[test]
fn a_plan_uses_the_drivers_own_delete() {
    let pg = dbine_drivers::find("postgres").expect("postgres driver");
    let target = ObjectRef {
        kind: "table".into(),
        schema: Some("public".into()),
        name: "orders".into(),
    };
    let keys = vec![
        vec![("id".to_string(), serde_json::json!(7))],
        vec![("code".to_string(), serde_json::json!("O'Brien"))],
    ];
    let p = super::plan(pg.as_ref(), &target, &keys, &[]).expect("postgres enforces its keys");
    assert_eq!(p.quote, Quote::Double);
    assert_eq!(
        p.wheres,
        vec![
            "\"id\" = 7".to_string(),
            "\"code\" = E'O''Brien'".to_string()
        ]
    );
    let ms = dbine_drivers::find("sqlserver").expect("sqlserver driver");
    let p =
        super::plan(ms.as_ref(), &target, &keys[..1], &[]).expect("sql server enforces its keys");
    assert_eq!(p.quote, Quote::Bracket);
    assert_eq!(p.wheres, vec!["[id] = 7".to_string()]);
    // Nothing to delete, or keys the engine doesn't enforce: no plan.
    assert!(super::plan(pg.as_ref(), &target, &[], &[]).is_none());
    for informational in ["snowflake", "bigquery", "databricks"] {
        if let Some(d) = dbine_drivers::find(informational) {
            assert!(
                super::plan(d.as_ref(), &target, &keys, &[]).is_none(),
                "{informational}"
            );
        }
    }
}

#[test]
fn every_enforcing_engine_says_so_and_informational_ones_dont() {
    for id in [
        "postgres",
        "mysql",
        "mariadb",
        "sqlite",
        "sqlserver",
        "oracle",
        "db2",
        "cockroachdb",
        "firebird",
        "duckdb",
    ] {
        let d = dbine_drivers::find(id).unwrap_or_else(|| panic!("no driver {id}"));
        let c = d.capabilities();
        assert!(c.enforced_foreign_keys && c.foreign_keys, "{id}");
    }
    for id in [
        "redshift",
        "fabric",
        "snowflake",
        "bigquery",
        "databricks",
        "vertica",
        "mongodb",
        "redis",
        "clickhouse",
    ] {
        if let Some(d) = dbine_drivers::find(id) {
            assert!(!d.capabilities().enforced_foreign_keys, "{id}");
        }
    }
}

#[test]
fn counts_nest_one_exists_per_level() {
    let tables = shop();
    let root = &tables[0];
    let items = incoming(&tables, root, &[]);
    let to_items = items
        .iter()
        .find(|e| e.child.name == "order_items")
        .unwrap();
    assert_eq!(
        count_sql(Quote::Double, root, "\"id\" = 1", &[to_items]),
        "SELECT COUNT(*) FROM \"order_items\" t1 WHERE EXISTS (SELECT 1 FROM \"orders\" t0 WHERE t0.\"id\" = t1.\"order_id\" AND (\"id\" = 1))"
    );
    let below = incoming(&tables, to_items.child, &[]);
    let to_notes = below.iter().find(|e| e.child.name == "item_notes").unwrap();
    assert_eq!(
        count_sql(Quote::Bracket, root, "[id] = 1", &[to_items, to_notes]),
        "SELECT COUNT(*) FROM [item_notes] t2 WHERE EXISTS (SELECT 1 FROM [order_items] t1 WHERE t1.[id] = t2.[item_id] AND \
         EXISTS (SELECT 1 FROM [orders] t0 WHERE t0.[id] = t1.[order_id] AND ([id] = 1)))"
    );
}

#[test]
fn composite_and_schema_qualified_keys_pair_their_columns() {
    let parent = TableSchema {
        primary_key: Some(KeyDef {
            name: None,
            columns: vec!["a".into(), "b".into()],
        }),
        ..table(Some("app"), "p", vec![])
    };
    let child = table(
        Some("other"),
        "c",
        vec![ForeignKeyDef {
            name: Some("fk_c".into()),
            columns: vec!["pa".into(), "pb".into()],
            ref_schema: Some("app".into()),
            ref_table: "p".into(),
            // A bare `REFERENCES p`: the primary key.
            ref_columns: vec![],
            on_delete: Some("CASCADE".into()),
            on_update: None,
        }],
    );
    let tables = vec![parent, child];
    let edges = incoming(&tables, &tables[0], &[]);
    assert_eq!(edges.len(), 1);
    assert_eq!(
        count_sql(Quote::Backtick, &tables[0], "`a` = 1 AND `b` = 2", &[&edges[0]]),
        "SELECT COUNT(*) FROM `other`.`c` t1 WHERE EXISTS (SELECT 1 FROM `app`.`p` t0 WHERE t0.`a` = t1.`pa` AND t0.`b` = t1.`pb` AND (`a` = 1 AND `b` = 2))"
    );
}

#[tokio::test]
async fn the_walk_follows_cascades_and_reports_each_action() {
    let tables = shop();
    let mut c = Fake::default();
    for (t, n) in [
        ("\"order_items\"", 9),
        ("\"shipments\"", 3),
        ("\"invoices\"", 2),
        ("\"returns\"", 0),
        ("\"item_notes\"", 4),
        ("\"item_locks\"", 1),
    ] {
        c.rows.insert(t.into(), n);
    }
    let p = walk(&tables, &tables[0], &plan(3), &[], &mut c, later())
        .await
        .unwrap();
    assert!(p.supported && p.enforced);
    assert_eq!(p.partial, None);
    let summary: Vec<_> = p
        .items
        .iter()
        .map(|n| (n.table.name.as_str(), n.action, n.rows))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("order_items", DeleteAction::Cascade, Some(9)),
            ("shipments", DeleteAction::SetNull, Some(3)),
            ("invoices", DeleteAction::Block, Some(2)),
            ("returns", DeleteAction::SetDefault, Some(0)),
        ]
    );
    // Only the cascade goes on, to its own keys.
    let below: Vec<_> = p.items[0]
        .children
        .iter()
        .map(|n| (n.table.name.as_str(), n.action, n.rows))
        .collect();
    assert_eq!(
        below,
        vec![
            ("item_notes", DeleteAction::Cascade, Some(4)),
            ("item_locks", DeleteAction::Block, Some(1))
        ]
    );
    assert!(p.items[1..].iter().all(|n| n.children.is_empty()));
    // The invoices and the locks under the items both stop the delete.
    assert_eq!(p.blocking, 3);
    assert_eq!(c.seen.len(), 6);
    assert!(c
        .seen
        .iter()
        .all(|s| s.contains("((\"id\" = 1) OR (\"id\" = 2) OR (\"id\" = 3))")));
}

#[tokio::test]
async fn a_cascade_with_no_rows_stops_there() {
    let tables = shop();
    let mut c = Fake::default();
    c.rows.insert("\"item_notes\"".into(), 5);
    let p = walk(&tables, &tables[0], &plan(1), &[], &mut c, later())
        .await
        .unwrap();
    assert_eq!(p.items[0].rows, Some(0));
    assert!(p.items[0].children.is_empty());
    assert_eq!(c.seen.len(), 4);
}

#[tokio::test]
async fn a_self_reference_ends_at_the_depth_limit_as_partial() {
    let tables = vec![table(
        None,
        "employees",
        vec![fk("fk_boss", "boss_id", "employees", Some("CASCADE"))],
    )];
    let mut c = Fake {
        every: Some(1),
        ..Default::default()
    };
    let p = walk(&tables, &tables[0], &plan(1), &[], &mut c, later())
        .await
        .unwrap();
    assert_eq!(p.partial, Some(Limit::Depth));
    let mut n = &p.items[0];
    let mut depth = 1;
    assert!(n.repeated);
    while let Some(next) = n.children.first() {
        assert!(next.repeated);
        n = next;
        depth += 1;
    }
    assert_eq!(depth, MAX_DEPTH);
    assert!(n.truncated);
    assert_eq!(c.seen.len(), MAX_DEPTH);
}

#[tokio::test]
async fn a_cycle_between_two_tables_ends_too() {
    let tables = vec![
        table(None, "a", vec![fk("fk_a", "b_id", "b", Some("CASCADE"))]),
        table(None, "b", vec![fk("fk_b", "a_id", "a", Some("CASCADE"))]),
    ];
    let mut c = Fake {
        every: Some(2),
        ..Default::default()
    };
    let p = walk(&tables, &tables[0], &plan(1), &[], &mut c, later())
        .await
        .unwrap();
    assert_eq!(p.partial, Some(Limit::Depth));
    assert!(!p.items[0].repeated, "b isn't above itself yet");
    assert!(p.items[0].children[0].repeated, "a is the root");
}

#[tokio::test]
async fn too_many_tables_stop_at_the_node_limit() {
    let mut tables = vec![table(None, "hub", vec![])];
    for i in 0..MAX_NODES + 5 {
        tables.push(table(
            None,
            &format!("leaf{i}"),
            vec![fk(&format!("fk{i}"), "hub_id", "hub", None)],
        ));
    }
    let mut c = Fake::default();
    let p = walk(&tables, &tables[0], &plan(1), &[], &mut c, later())
        .await
        .unwrap();
    assert_eq!(p.items.len(), MAX_NODES);
    assert_eq!(p.partial, Some(Limit::Nodes));
}

#[tokio::test]
async fn out_of_time_leaves_the_rest_uncounted() {
    let tables = shop();
    let mut c = Fake::default();
    let p = walk(&tables, &tables[0], &plan(1), &[], &mut c, Instant::now())
        .await
        .unwrap();
    assert_eq!(p.partial, Some(Limit::Time));
    assert!(p.items.iter().all(|n| n.rows.is_none()));
    assert!(c.seen.is_empty());
}

#[tokio::test]
async fn a_failed_count_is_said_and_the_others_go_on() {
    let tables = shop();
    let mut c = Fake {
        fail: Some("\"shipments\"".into()),
        ..Default::default()
    };
    c.rows.insert("\"invoices\"".into(), 1);
    let p = walk(&tables, &tables[0], &plan(1), &[], &mut c, later())
        .await
        .unwrap();
    assert_eq!(p.partial, Some(Limit::Failed));
    let ship = p
        .items
        .iter()
        .find(|n| n.table.name == "shipments")
        .unwrap();
    assert_eq!(
        (ship.rows, ship.error.as_deref()),
        (None, Some("permission denied"))
    );
    assert_eq!(p.blocking, 1);
}

#[tokio::test]
async fn many_rows_are_counted_in_chunks_that_add_up() {
    let tables = vec![
        table(None, "orders", vec![]),
        table(
            None,
            "lines",
            vec![fk("fk_l", "order_id", "orders", Some("CASCADE"))],
        ),
    ];
    let mut c = Fake {
        every: Some(10),
        ..Default::default()
    };
    let p = walk(
        &tables,
        &tables[0],
        &plan(ROWS_PER_QUERY * 2 + 1),
        &[],
        &mut c,
        later(),
    )
    .await
    .unwrap();
    assert_eq!(c.seen.len(), 3);
    assert_eq!(p.items[0].rows, Some(30));
}

#[tokio::test]
async fn keys_the_engine_doesnt_enforce_act_on_nothing() {
    let tables = shop();
    let idle = vec![IdleKey {
        schema: None,
        table: "INVOICES".into(),
        name: "FK_INV".into(),
    }];
    let mut c = Fake::default();
    let p = walk(&tables, &tables[0], &plan(1), &idle, &mut c, later())
        .await
        .unwrap();
    assert!(p.items.iter().all(|n| n.table.name != "invoices"));
}

#[test]
fn counts_read_numbers_however_the_driver_gives_them() {
    use dbine_driver::{QueryOutcome, StatementResult};
    let out = |v: Value| QueryOutcome {
        results: vec![StatementResult {
            columns: vec![ResultColumn {
                name: "count".into(),
                ..Default::default()
            }],
            rows: vec![vec![v]],
            ..Default::default()
        }],
        ..Default::default()
    };
    assert_eq!(count_of(&out(serde_json::json!(9))), Some(9));
    assert_eq!(count_of(&out(serde_json::json!("12"))), Some(12));
    assert_eq!(count_of(&out(serde_json::json!("3.0"))), Some(3));
    assert_eq!(count_of(&out(Value::Null)), None);
    assert_eq!(count_of(&QueryOutcome::default()), None);
}
