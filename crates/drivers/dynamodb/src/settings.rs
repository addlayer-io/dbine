//! "Comparar configuración" (docs/config-compare.md) on DynamoDB. A
//! "server" is an account in a region: DynamoDB has no server settings and
//! no version (it's a service: the version shown is its API's, 2012-08-10).
//! What its API reads:
//!
//! - **Account:** the region and the capacity quotas of `DescribeLimits`
//!   (read-only here: Service Quotas changes them).
//! - **Tables** (the database's settings, named `<table>/<setting>`; at
//!   most [`MAX_TABLES`]): from `DescribeTable` the billing mode, the
//!   provisioned and on-demand throughput, the table class, deletion
//!   protection, the stream, the encryption and the global table's replica
//!   regions; `DescribeTimeToLive`, `DescribeContinuousBackups` (PITR and
//!   its recovery period) and `DescribeContributorInsights`. Settings made
//!   of several values (throughput, stream, TTL, PITR) are one JSON object
//!   in the API's own names, so the script can take them whole.
//! - **Script:** one `ALTER TABLE "t" {…}` per table (the driver's
//!   extension: UpdateTable, UpdateTimeToLive, UpdateContinuousBackups,
//!   UpdateContributorInsights; see `admin`).
//!
//! DynamoDB Local lacks some of those calls: what it doesn't answer is
//! left out with a note.

use crate::monitor::MAX_TABLES;
use crate::DynamoSession;
use aws_sdk_dynamodb::error::ProvideErrorMetadata;
use aws_sdk_dynamodb::types::{
    BillingMode, ContributorInsightsStatus, PointInTimeRecoveryStatus, TableClass,
    TableDescription, TimeToLiveStatus,
};
use dbine_driver::settings::{
    ServerSettings, Setting, SettingsChanges, SCOPE_DATABASE, SCOPE_SERVER,
};
use dbine_driver::sql::{quote_ident, Quote};
use dbine_driver::{Error, Result, SyncScript};
use futures::stream::{self, StreamExt};
use serde_json::{json, Map, Value as Json};
use std::collections::{BTreeMap, BTreeSet};

const BILLING: &str = "BillingMode";
const THROUGHPUT: &str = "ProvisionedThroughput";
const ON_DEMAND: &str = "OnDemandThroughput";
const CLASS: &str = "TableClass";
const PROTECTION: &str = "DeletionProtectionEnabled";
const STREAM: &str = "StreamSpecification";
const SSE: &str = "SSEType";
const REPLICAS: &str = "Replicas";
const TTL: &str = "TimeToLiveSpecification";
const PITR: &str = "PointInTimeRecoverySpecification";
const INSIGHTS: &str = "ContributorInsightsEnabled";

/// What one table's settings are, as `(name, value, kind, default)`.
type Row = (
    &'static str,
    Option<String>,
    &'static str,
    Option<&'static str>,
);

/// A table's settings from its `DescribeTable`.
fn described(t: &TableDescription) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let billing = t
        .billing_mode_summary()
        .and_then(|b| b.billing_mode())
        .cloned()
        .unwrap_or(BillingMode::Provisioned);
    out.push((
        BILLING,
        Some(billing.as_str().into()),
        "enum",
        Some("PROVISIONED"),
    ));
    // Both capacities are always there (`None` when the other mode is
    // on), so a change of mode can take its capacity along.
    let provisioned = t
        .provisioned_throughput()
        .filter(|_| billing == BillingMode::Provisioned)
        .map(|p| {
            json!({
                "ReadCapacityUnits": p.read_capacity_units().unwrap_or(0),
                "WriteCapacityUnits": p.write_capacity_units().unwrap_or(0),
            })
            .to_string()
        });
    out.push((THROUGHPUT, provisioned, "string", None));
    // On demand without a maximum is -1 (or nothing): no value.
    let on_demand = t
        .on_demand_throughput()
        .filter(|_| billing == BillingMode::PayPerRequest)
        .map(|o| {
            let mut m = Map::new();
            for (k, v) in [
                ("MaxReadRequestUnits", o.max_read_request_units()),
                ("MaxWriteRequestUnits", o.max_write_request_units()),
            ] {
                if let Some(v) = v.filter(|v| *v > 0) {
                    m.insert(k.into(), v.into());
                }
            }
            m
        })
        .filter(|m| !m.is_empty())
        .map(|m| Json::Object(m).to_string());
    out.push((ON_DEMAND, on_demand, "string", None));
    out.push((
        CLASS,
        Some(
            t.table_class_summary()
                .and_then(|c| c.table_class())
                .cloned()
                .unwrap_or(TableClass::Standard)
                .as_str()
                .into(),
        ),
        "enum",
        Some("STANDARD"),
    ));
    out.push((
        PROTECTION,
        Some(t.deletion_protection_enabled().unwrap_or(false).to_string()),
        "bool",
        Some("false"),
    ));
    let stream = match t.stream_specification() {
        Some(s) if s.stream_enabled() => json!({
            "StreamEnabled": true,
            "StreamViewType": s.stream_view_type().map(|v| v.as_str()).unwrap_or_default(),
        }),
        _ => json!({ "StreamEnabled": false }),
    };
    out.push((STREAM, Some(stream.to_string()), "string", None));
    out.push((
        SSE,
        Some(
            t.sse_description()
                .and_then(|s| s.sse_type())
                .map(|s| s.as_str().to_string())
                .unwrap_or_else(|| "DEFAULT".into()),
        ),
        "enum",
        Some("DEFAULT"),
    ));
    let mut regions: Vec<&str> = t
        .replicas()
        .iter()
        .filter_map(|r| r.region_name())
        .collect();
    if !regions.is_empty() {
        regions.sort();
        out.push((REPLICAS, Some(regions.join(",")), "list", None));
    }
    out
}

/// The TTL as `ALTER TABLE` takes it; `None` while it's changing.
fn ttl_value(status: Option<&TimeToLiveStatus>, attribute: Option<&str>) -> Option<String> {
    match status? {
        TimeToLiveStatus::Enabled => Some(
            json!({ "Enabled": true, "AttributeName": attribute.unwrap_or_default() }).to_string(),
        ),
        TimeToLiveStatus::Disabled => Some(json!({ "Enabled": false }).to_string()),
        _ => None,
    }
}

fn pitr_value(status: Option<&PointInTimeRecoveryStatus>, days: Option<i32>) -> String {
    match status {
        Some(PointInTimeRecoveryStatus::Enabled) => {
            let mut v = json!({ "PointInTimeRecoveryEnabled": true });
            if let Some(d) = days {
                v["RecoveryPeriodInDays"] = d.into();
            }
            v.to_string()
        }
        _ => json!({ "PointInTimeRecoveryEnabled": false }).to_string(),
    }
}

/// A call the endpoint doesn't have (DynamoDB Local) or the user can't
/// make: both are noted once; a lost connection is the error.
enum Missing {
    Unknown,
    Refused(String),
}

fn missing<E, R>(e: aws_sdk_dynamodb::error::SdkError<E, R>) -> std::result::Result<Missing, Error>
where
    E: ProvideErrorMetadata + std::error::Error + Send + Sync + 'static,
    R: std::fmt::Debug,
{
    if e.code() == Some("UnknownOperationException") {
        return Ok(Missing::Unknown);
    }
    match crate::err(e) {
        Error::Query(m) => Ok(Missing::Refused(m)),
        other => Err(other),
    }
}

/// One table's name, settings and the reads it couldn't make.
type Table = (String, Vec<Row>, Vec<(&'static str, Missing)>);

/// One table's settings: `DescribeTable` and the three other reads.
async fn table(s: &DynamoSession, name: String) -> Result<Table> {
    let mut notes = Vec::new();
    let mut note = |what: &'static str, m: Missing| notes.push((what, m));
    let mut rows = match s.client.describe_table().table_name(&name).send().await {
        Ok(d) => d.table().map(described).unwrap_or_default(),
        Err(e) => {
            note("DescribeTable", missing(e)?);
            Vec::new()
        }
    };
    match s
        .client
        .describe_time_to_live()
        .table_name(&name)
        .send()
        .await
    {
        Ok(t) => {
            let d = t.time_to_live_description();
            if let Some(v) = ttl_value(
                d.and_then(|d| d.time_to_live_status()),
                d.and_then(|d| d.attribute_name()),
            ) {
                rows.push((TTL, Some(v), "string", None));
            }
        }
        Err(e) => note("DescribeTimeToLive", missing(e)?),
    }
    match s
        .client
        .describe_continuous_backups()
        .table_name(&name)
        .send()
        .await
    {
        Ok(b) => {
            let p = b
                .continuous_backups_description()
                .and_then(|d| d.point_in_time_recovery_description());
            rows.push((
                PITR,
                Some(pitr_value(
                    p.and_then(|p| p.point_in_time_recovery_status()),
                    p.and_then(|p| p.recovery_period_in_days()),
                )),
                "string",
                None,
            ));
        }
        Err(e) => note("DescribeContinuousBackups", missing(e)?),
    }
    match s
        .client
        .describe_contributor_insights()
        .table_name(&name)
        .send()
        .await
    {
        Ok(c) => rows.push((
            INSIGHTS,
            Some(
                matches!(
                    c.contributor_insights_status(),
                    Some(ContributorInsightsStatus::Enabled | ContributorInsightsStatus::Enabling)
                )
                .to_string(),
            ),
            "bool",
            Some("false"),
        )),
        Err(e) => note("DescribeContributorInsights", missing(e)?),
    }
    Ok((name, rows, notes))
}

pub(crate) async fn read(s: &DynamoSession) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        // A service has no version of its own: this is its API's.
        version: "2012-08-10".into(),
        edition: Some(
            if s.local {
                "DynamoDB local"
            } else {
                "Amazon DynamoDB"
            }
            .into(),
        ),
        ..Default::default()
    };
    out.notes.push(
        "DynamoDB es un servicio: no tiene configuración del servidor y la versión es la de su \
         API; se comparan las cuotas de la cuenta y la configuración de cada tabla."
            .into(),
    );
    out.settings.push(Setting {
        category: Some("Account".into()),
        kind: Some("string".into()),
        read_only: true,
        host_specific: true,
        ..Setting::server("region", Some(s.region.clone()))
    });
    match s.client.describe_limits().send().await {
        Ok(l) => {
            for (name, v) in [
                (
                    "AccountMaxReadCapacityUnits",
                    l.account_max_read_capacity_units(),
                ),
                (
                    "AccountMaxWriteCapacityUnits",
                    l.account_max_write_capacity_units(),
                ),
                (
                    "TableMaxReadCapacityUnits",
                    l.table_max_read_capacity_units(),
                ),
                (
                    "TableMaxWriteCapacityUnits",
                    l.table_max_write_capacity_units(),
                ),
            ] {
                if let Some(v) = v {
                    out.settings.push(Setting {
                        category: Some("Account".into()),
                        kind: Some("integer".into()),
                        description: Some(
                            "Cuota de la cuenta: se cambia en Service Quotas.".into(),
                        ),
                        read_only: true,
                        ..Setting::server(name, Some(v.to_string()))
                    });
                }
            }
        }
        Err(e) => {
            if let Missing::Refused(m) = missing(e)? {
                out.notes.push(format!(
                    "No se pudieron leer las cuotas (DescribeLimits): {m}"
                ));
            }
        }
    }

    let names = s.table_names().await?;
    if names.len() > MAX_TABLES {
        out.notes.push(format!(
            "Se leyó la configuración de las primeras {MAX_TABLES} tablas de {}.",
            names.len()
        ));
    }
    let tables: Vec<Result<Table>> = stream::iter(names.into_iter().take(MAX_TABLES))
        .map(|t| table(s, t))
        .buffer_unordered(8)
        .collect()
        .await;
    let mut refused: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut unknown: BTreeSet<&str> = BTreeSet::new();
    let mut tables = tables.into_iter().collect::<Result<Vec<_>>>()?;
    tables.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, rows, notes) in tables {
        for (what, m) in notes {
            match m {
                Missing::Unknown => {
                    unknown.insert(what);
                }
                Missing::Refused(m) => refused
                    .entry(format!("{what}: {m}"))
                    .or_default()
                    .push(name.clone()),
            }
        }
        for (setting, value, kind, default) in rows {
            out.settings.push(Setting {
                category: Some(name.clone()),
                kind: Some(kind.into()),
                default: default.map(str::to_string),
                read_only: setting == REPLICAS,
                restart: Some(false),
                ..Setting::database(format!("{name}/{setting}"), value)
            });
        }
    }
    if !unknown.is_empty() {
        out.notes.push(format!(
            "Este endpoint no tiene {}: esa configuración de las tablas no se compara.",
            unknown.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    for (n, tables) in refused {
        out.notes
            .push(format!("No se pudo leer en {}: {n}", tables.join(", ")));
    }
    Ok(out)
}

/// The statements that give the tables `changes`: one `ALTER TABLE` per
/// table, with the settings in the API's names.
pub(crate) fn script(changes: &SettingsChanges) -> Result<SyncScript> {
    let mut out = SyncScript::default();
    let mut bodies: BTreeMap<String, Map<String, Json>> = BTreeMap::new();
    let mut no_throughput: BTreeSet<String> = BTreeSet::new();
    for c in &changes.settings {
        let name = c.name.as_str();
        if c.scope == SCOPE_SERVER {
            out.warnings.push(format!(
                "«{name}» es de la cuenta: se cambia en Service Quotas o al conectarse a otra \
                 región, no con un comando: quedó afuera."
            ));
            continue;
        }
        if c.scope != SCOPE_DATABASE {
            out.warnings.push(format!(
                "«{name}»: alcance «{}» desconocido: quedó afuera.",
                c.scope
            ));
            continue;
        }
        let Some((table, setting)) = name.rsplit_once('/') else {
            out.warnings
                .push(format!("«{name}» no es «tabla/opción»: quedó afuera."));
            continue;
        };
        let json_of = |v: &str| serde_json::from_str::<Json>(v).ok().filter(Json::is_object);
        let value = c.value.as_deref();
        let entry: Option<(&str, Json)> = match setting {
            BILLING | CLASS => Some((
                setting,
                Json::String(
                    value
                        .unwrap_or(if setting == BILLING {
                            "PROVISIONED"
                        } else {
                            "STANDARD"
                        })
                        .to_string(),
                ),
            )),
            SSE => Some((
                "SSESpecification",
                match value.unwrap_or("DEFAULT") {
                    "DEFAULT" | "AES256" => json!({ "Enabled": false }),
                    t => json!({ "Enabled": true, "SSEType": t }),
                },
            )),
            PROTECTION | INSIGHTS => {
                let v = value.unwrap_or("false");
                match v {
                    "true" | "false" => Some((setting, Json::Bool(v == "true"))),
                    _ => {
                        out.warnings.push(format!(
                            "«{name}»: «{v}» no es true ni false: quedó afuera."
                        ));
                        None
                    }
                }
            }
            STREAM | PITR => match value {
                None => Some((
                    setting,
                    if setting == STREAM {
                        json!({ "StreamEnabled": false })
                    } else {
                        json!({ "PointInTimeRecoveryEnabled": false })
                    },
                )),
                Some(v) => json_of(v).map(|j| (setting, j)),
            },
            // No throughput: it goes with a change to on demand (below).
            THROUGHPUT if value.is_none() => {
                bodies.entry(table.to_string()).or_default();
                no_throughput.insert(table.to_string());
                continue;
            }
            // No maximum on demand: -1 takes it off.
            ON_DEMAND if value.is_none() => Some((
                setting,
                json!({ "MaxReadRequestUnits": -1, "MaxWriteRequestUnits": -1 }),
            )),
            THROUGHPUT | ON_DEMAND | TTL => match value.and_then(json_of) {
                Some(j) => Some((setting, j)),
                None if value.is_none() => {
                    out.warnings.push(format!(
                        "«{name}» no tiene un valor por omisión al que volver: quedó afuera."
                    ));
                    continue;
                }
                None => None,
            },
            REPLICAS => {
                out.warnings.push(format!(
                    "«{name}»: las réplicas de una tabla global se agregan o se quitan desde la \
                     consola de AWS (o UpdateTable con ReplicaUpdates): quedó afuera."
                ));
                continue;
            }
            _ => {
                out.warnings.push(format!(
                    "«{name}» no se cambia con ALTER TABLE: quedó afuera."
                ));
                continue;
            }
        };
        match entry {
            Some((k, v)) => {
                bodies
                    .entry(table.to_string())
                    .or_default()
                    .insert(k.to_string(), v);
            }
            None => out.warnings.push(format!(
                "«{name}»: el valor no es el JSON que espera DynamoDB: quedó afuera."
            )),
        }
    }
    for (table, mut body) in bodies {
        let billing = body.get(BILLING).and_then(Json::as_str).map(str::to_string);
        match billing.as_deref() {
            // On demand: the provisioned throughput goes.
            Some("PAY_PER_REQUEST") => {
                body.remove(THROUGHPUT);
            }
            // Back to provisioned capacity needs its throughput, and the
            // on-demand maximum goes.
            Some("PROVISIONED") => {
                body.remove(ON_DEMAND);
                if !body.contains_key(THROUGHPUT) {
                    out.warnings.push(format!(
                        "«{table}»: pasar a PROVISIONED necesita ProvisionedThroughput; agregalo \
                         al ALTER TABLE antes de correrlo."
                    ));
                }
            }
            _ => {
                if no_throughput.contains(&table) {
                    out.warnings.push(format!(
                        "«{table}/{THROUGHPUT}»: sin capacidad aprovisionada la tabla tiene que \
                         pasar a PAY_PER_REQUEST (BillingMode): quedó afuera."
                    ));
                }
            }
        }
        if body.is_empty() {
            continue;
        }
        out.statements.push(format!(
            "ALTER TABLE {} {}",
            quote_ident(Quote::Double, &table),
            Json::Object(body)
        ));
    }
    if !out.statements.is_empty() {
        out.warnings.push(
            "DynamoDB permite cambiar el modo de facturación de una tabla una vez cada 24 horas; \
             cada ALTER TABLE espera a que la tabla vuelva a estar activa."
                .into(),
        );
    }
    for e in &changes.extensions {
        out.warnings.push(format!(
            "«{}»: DynamoDB no tiene extensiones: quedó afuera.",
            e.name
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbine_driver::settings::SettingChange;

    fn change(name: &str, value: Option<&str>) -> SettingChange {
        SettingChange {
            scope: SCOPE_DATABASE.into(),
            name: name.into(),
            value: value.map(str::to_string),
            unit: None,
            restart: Some(false),
        }
    }

    #[test]
    fn one_alter_table_per_table() {
        let s = script(&SettingsChanges {
            database: Some("default".into()),
            settings: vec![
                change("orders/BillingMode", Some("PAY_PER_REQUEST")),
                change(
                    "orders/ProvisionedThroughput",
                    Some(r#"{"ReadCapacityUnits":5,"WriteCapacityUnits":5}"#),
                ),
                change(
                    "orders/TimeToLiveSpecification",
                    Some(r#"{"Enabled":true,"AttributeName":"expires"}"#),
                ),
                change("orders/DeletionProtectionEnabled", Some("true")),
                change("my.table/PointInTimeRecoverySpecification", None),
                change("my.table/TableClass", Some("STANDARD_INFREQUENT_ACCESS")),
                change("my.table/ContributorInsightsEnabled", Some("true")),
                change("my.table/SSEType", Some("KMS")),
                change(
                    "my.table/StreamSpecification",
                    Some(r#"{"StreamEnabled":true,"StreamViewType":"NEW_IMAGE"}"#),
                ),
                change("x/Replicas", Some("us-east-1,eu-west-1")),
                change("x/OnDemandThroughput", None),
                change("x/TimeToLiveSpecification", Some("nope")),
                change("y/ProvisionedThroughput", None),
                SettingChange {
                    scope: SCOPE_SERVER.into(),
                    ..change("TableMaxReadCapacityUnits", Some("1"))
                },
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(s.statements.len(), 3, "{:?}", s.statements);
        let body = |i: usize| -> Json {
            serde_json::from_str(
                s.statements[i]
                    .split_once(" {")
                    .map(|(_, b)| b)
                    .map(|b| format!("{{{b}"))
                    .unwrap()
                    .as_str(),
            )
            .unwrap()
        };
        assert!(s.statements[0].starts_with("ALTER TABLE \"my.table\" {"));
        assert_eq!(
            body(0),
            json!({
                "PointInTimeRecoverySpecification": {"PointInTimeRecoveryEnabled": false},
                "TableClass": "STANDARD_INFREQUENT_ACCESS",
                "ContributorInsightsEnabled": true,
                "SSESpecification": {"Enabled": true, "SSEType": "KMS"},
                "StreamSpecification": {"StreamEnabled": true, "StreamViewType": "NEW_IMAGE"},
            })
        );
        assert!(s.statements[1].starts_with("ALTER TABLE \"orders\" {"));
        // On demand: the provisioned throughput goes.
        assert_eq!(
            body(1),
            json!({
                "BillingMode": "PAY_PER_REQUEST",
                "TimeToLiveSpecification": {"Enabled": true, "AttributeName": "expires"},
                "DeletionProtectionEnabled": true,
            })
        );
        // No on-demand maximum is -1.
        assert_eq!(
            body(2),
            json!({"OnDemandThroughput": {"MaxReadRequestUnits": -1, "MaxWriteRequestUnits": -1}})
        );
        // Every body is one the extension takes.
        for st in &s.statements {
            let Some(crate::admin::Admin::AlterTable { spec, .. }) =
                crate::admin::parse_admin(st).unwrap()
            else {
                panic!("{st}")
            };
            crate::admin::alter_spec(&spec).unwrap();
        }
        let all = s.warnings.join("\n");
        for w in [
            "x/Replicas",
            "x/TimeToLiveSpecification",
            "y/ProvisionedThroughput",
            "Service Quotas",
        ] {
            assert!(all.contains(w), "{w}: {all}");
        }
    }

    #[test]
    fn back_to_provisioned_needs_throughput() {
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![change("t/BillingMode", None)],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![r#"ALTER TABLE "t" {"BillingMode":"PROVISIONED"}"#]
        );
        assert!(s.warnings[0].contains("ProvisionedThroughput"));
        // With its throughput, and the on-demand maximum dropped.
        let s = script(&SettingsChanges {
            database: None,
            settings: vec![
                change("t/BillingMode", Some("PROVISIONED")),
                change(
                    "t/ProvisionedThroughput",
                    Some(r#"{"ReadCapacityUnits":1,"WriteCapacityUnits":1}"#),
                ),
                change("t/OnDemandThroughput", None),
            ],
            extensions: vec![],
        })
        .unwrap();
        assert_eq!(
            s.statements,
            vec![
                r#"ALTER TABLE "t" {"BillingMode":"PROVISIONED","ProvisionedThroughput":{"ReadCapacityUnits":1,"WriteCapacityUnits":1}}"#
            ]
        );
        assert!(!s.warnings.iter().any(|w| w.contains("necesita")));
    }

    #[test]
    fn values() {
        let parsed = |v: Option<String>| v.and_then(|v| serde_json::from_str::<Json>(&v).ok());
        assert_eq!(
            parsed(ttl_value(Some(&TimeToLiveStatus::Enabled), Some("exp"))),
            Some(json!({"AttributeName": "exp", "Enabled": true}))
        );
        assert_eq!(
            ttl_value(Some(&TimeToLiveStatus::Enabling), Some("exp")),
            None
        );
        assert_eq!(
            parsed(Some(pitr_value(
                Some(&PointInTimeRecoveryStatus::Enabled),
                Some(35)
            ))),
            Some(json!({"PointInTimeRecoveryEnabled": true, "RecoveryPeriodInDays": 35}))
        );
        let t = TableDescription::builder()
            .billing_mode_summary(
                aws_sdk_dynamodb::types::BillingModeSummary::builder()
                    .billing_mode(BillingMode::PayPerRequest)
                    .build(),
            )
            .build();
        let rows = described(&t);
        let get = |n: &str| rows.iter().find(|r| r.0 == n).and_then(|r| r.1.clone());
        assert_eq!(get(BILLING).as_deref(), Some("PAY_PER_REQUEST"));
        assert_eq!(get(CLASS).as_deref(), Some("STANDARD"));
        assert_eq!(get(PROTECTION).as_deref(), Some("false"));
        assert_eq!(get(STREAM).as_deref(), Some(r#"{"StreamEnabled":false}"#));
        // Both capacities are there, without a value when not in use.
        assert!(rows.iter().any(|r| r.0 == THROUGHPUT && r.1.is_none()));
        assert!(rows.iter().any(|r| r.0 == ON_DEMAND && r.1.is_none()));
    }
}
