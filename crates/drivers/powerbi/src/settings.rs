//! "Comparar configuración" (docs/config-compare.md) on Power BI and Fabric:
//! a service with no version and no server settings of its own. What a
//! connection can compare is where the model runs and how it's set up.
//!
//! - **Server:** the model's workspace (shared or dedicated capacity) and
//!   its capacity (SKU, state, region; `GET /capacities`). The edition is
//!   the license: Pro, Premium per user, Premium, Fabric or Embedded.
//! - **Database** (the model): compatibility level, culture and table
//!   storage modes (the model's metadata), storage format, query scale-out,
//!   effective identity, gateway, owner (`GET …/datasets/{id}`) and the
//!   refresh schedule (`GET …/refreshSchedule`).
//! - **Not read:** the tenant settings (Admin portal → Tenant settings): only
//!   Fabric's admin API has them (`GET /v1/admin/tenantsettings`), for a
//!   Fabric administrator with `Tenant.Read.All` on the Fabric API, a scope
//!   this driver's sign-in never asks for. A note says so.
//!
//! No script: nothing here changes through a statement (the capacity in
//! Azure or the Fabric admin portal; the model through the service or its
//! REST API), so the driver doesn't offer one.

use crate::catalog::{license, Model};
use crate::http::Priority;
use crate::meta::service::{named_model, Service};
use crate::meta::{is_fatal, short};
use crate::refresh::Schedule;
use dbine_driver::settings::{ServerSettings, Setting};
use dbine_driver::{Error, Result};
use serde_json::Value;

const TENANT_NOTE: &str =
    "La configuración del tenant (portal de administración → Tenant settings) \
     solo la da la API de administración de Fabric (GET /v1/admin/tenantsettings), con un \
     administrador de Fabric y el permiso Tenant.Read.All sobre la API de Fabric, que este \
     driver no pide: no se compara.";

/// What can't be read becomes a note; a lost connection or sign-in is an
/// error.
fn note(out: &mut ServerSettings, e: Error, what: &str) -> Result<()> {
    if is_fatal(&e) {
        return Err(e);
    }
    out.notes.push(format!("{what}: {}", short(&e)));
    Ok(())
}

fn setting(
    database: bool,
    category: &str,
    name: &str,
    value: Option<String>,
    kind: &str,
) -> Option<Setting> {
    let value = value?;
    let mut s = if database {
        Setting::database(name, Some(value))
    } else {
        Setting::server(name, Some(value))
    };
    s.category = Some(category.into());
    s.kind = Some(kind.into());
    s.restart = Some(false);
    Some(s)
}

/// The model's own settings (`GET …/datasets/{id}`).
fn model_settings(m: &Model) -> Vec<Setting> {
    let raw = &m.raw;
    let flag = |b: Option<bool>| b.map(|b| b.to_string());
    let raw_flag = |k: &str| raw.get(k).and_then(Value::as_bool).map(|b| b.to_string());
    let mut out: Vec<Setting> = [
        (
            "target_storage_mode",
            m.target_storage_mode.clone(),
            "enum",
            false,
        ),
        ("is_refreshable", flag(m.is_refreshable), "bool", true),
        (
            "is_effective_identity_required",
            flag(m.effective_identity_required),
            "bool",
            true,
        ),
        (
            "is_effective_identity_roles_required",
            raw_flag("isEffectiveIdentityRolesRequired"),
            "bool",
            true,
        ),
        (
            "is_on_prem_gateway_required",
            raw_flag("isOnPremGatewayRequired"),
            "bool",
            true,
        ),
        (
            "query_scale_out.auto_sync_read_only_replicas",
            raw.pointer("/queryScaleOutSettings/autoSyncReadOnlyReplicas")
                .and_then(Value::as_bool)
                .map(|b| b.to_string()),
            "bool",
            false,
        ),
        (
            "query_scale_out.max_read_only_replicas",
            raw.pointer("/queryScaleOutSettings/maxReadOnlyReplicas")
                .and_then(Value::as_i64)
                .map(|n| n.to_string()),
            "integer",
            false,
        ),
    ]
    .into_iter()
    .filter_map(|(name, value, kind, read_only)| {
        let mut s = setting(true, "Model", name, value, kind)?;
        s.read_only = read_only;
        s.source = Some("model".into());
        Some(s)
    })
    .collect();
    if let Some(mut s) = setting(
        true,
        "Model",
        "configured_by",
        m.configured_by.clone(),
        "string",
    ) {
        // The owner: a person or principal of this tenant.
        s.host_specific = true;
        s.source = Some("model".into());
        out.push(s);
    }
    out
}

/// The refresh schedule (`GET …/refreshSchedule`) as settings.
fn schedule_settings(s: &Schedule) -> Vec<Setting> {
    let list = |v: &[String]| (!v.is_empty()).then(|| v.join(","));
    [
        (
            "refresh_schedule.enabled",
            s.enabled.map(|b| b.to_string()),
            "bool",
        ),
        ("refresh_schedule.days", list(&s.days), "list"),
        ("refresh_schedule.times", list(&s.times), "list"),
        ("refresh_schedule.time_zone", s.time_zone.clone(), "string"),
        ("refresh_schedule.notify_option", s.notify.clone(), "enum"),
    ]
    .into_iter()
    .filter_map(|(name, value, kind)| {
        let mut x = setting(true, "Refresh schedule", name, value, kind)?;
        x.source = Some("model".into());
        Some(x)
    })
    .collect()
}

pub(crate) async fn read<S: Service>(s: &mut S, database: Option<&str>) -> Result<ServerSettings> {
    let mut out = ServerSettings {
        // A service: always the current release, no version to report.
        version: "Power BI".into(),
        ..Default::default()
    };
    let m = match named_model(s, database.unwrap_or("")).await {
        Ok(m) => m,
        Err(e) if is_fatal(&e) => return Err(e),
        Err(_) => {
            out.notes.push(
                "Elegí un modelo: la configuración de Power BI es la de su área de trabajo, su \
                 capacidad y el modelo."
                    .into(),
            );
            out.notes.push(TENANT_NOTE.into());
            return Ok(out);
        }
    };

    // Where it runs.
    if let Some(mut x) = setting(
        false,
        "Workspace",
        "workspace.on_dedicated_capacity",
        Some(m.workspace.on_dedicated_capacity.to_string()),
        "bool",
    ) {
        x.read_only = true;
        x.source = Some("workspace".into());
        out.settings.push(x);
    }
    if !m.workspace.on_dedicated_capacity {
        out.edition = Some("Pro (capacidad compartida)".into());
    } else if let Some(id) = m.workspace.capacity_id.clone() {
        match s.capacity(&id).await {
            Ok(Some(c)) => {
                out.edition = c.sku.as_deref().map(license);
                for (name, value, kind) in [
                    ("capacity.sku", c.sku.clone(), "enum"),
                    ("capacity.state", c.state.clone(), "enum"),
                    ("capacity.region", c.region.clone(), "string"),
                ] {
                    if let Some(mut x) = setting(false, "Capacity", name, value, kind) {
                        x.read_only = true;
                        x.source = Some("capacity".into());
                        out.settings.push(x);
                    }
                }
            }
            Ok(None) => {}
            Err(e) => note(&mut out, e, "No se pudo leer la capacidad")?,
        }
    }
    if out.edition.is_none() {
        out.notes.push(
            "La capacidad del área de trabajo no se ve con este usuario (hace falta ser admin o \
             colaborador de la capacidad): ni su SKU ni la licencia."
                .into(),
        );
    }
    out.notes.push(TENANT_NOTE.into());

    // The model.
    out.settings.extend(model_settings(&m));
    match crate::meta::model_for(s, &m).await {
        Ok(meta) => {
            let mut facts = Vec::new();
            facts.push((
                "compatibility_level",
                meta.compatibility_level.map(|c| c.to_string()),
                "integer",
            ));
            facts.push(("culture", meta.culture.clone(), "string"));
            let mut modes: Vec<String> = meta
                .plain_tables()
                .filter_map(|t| t.storage_mode.clone())
                .collect();
            modes.sort();
            modes.dedup();
            facts.push(("storage_modes", (!modes.is_empty()).then(|| modes.join(",")), "list"));
            for (name, value, kind) in facts {
                if let Some(mut x) = setting(true, "Model", name, value, kind) {
                    // Changed only through XMLA or the model's definition.
                    x.read_only = true;
                    x.source = Some("model".into());
                    out.settings.push(x);
                }
            }
            for n in &meta.notes {
                out.notes.push(n.clone());
            }
        }
        Err(e) => note(
            &mut out,
            e,
            "No se pudieron leer los metadatos del modelo (nivel de compatibilidad, referencia cultural)",
        )?,
    }
    if m.is_refreshable != Some(false) {
        match s
            .get(
                &format!("{}/refreshSchedule", m.path()),
                Priority::Background,
            )
            .await
        {
            Ok(v) => out
                .settings
                .extend(schedule_settings(&Schedule::from_json(&v))),
            Err(e) => note(
                &mut out,
                e,
                "No se pudo leer la programación de actualización (la ve el dueño del modelo)",
            )?,
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Capacity;
    use crate::http::Method;
    use crate::meta::fake::Fake;
    use dbine_driver::settings::{SCOPE_DATABASE, SCOPE_SERVER};

    const SCHEDULE: &str = include_str!("../tests/fixtures/rest_refresh_schedule.json");

    fn find<'a>(got: &'a ServerSettings, scope: &str, name: &str) -> &'a Setting {
        got.settings
            .iter()
            .find(|x| x.scope == scope && x.name == name)
            .unwrap_or_else(|| panic!("{scope} {name}: {:#?}", got.settings))
    }

    #[tokio::test]
    async fn capacity_model_and_schedule() {
        let mut f = Fake::writer();
        f.definition(crate::definition::tmsl::tests::SAMPLE);
        let cap = "0f084df7-c13d-451b-af5f-ed0c466403b2".to_string();
        {
            let m = f.model.as_mut().unwrap();
            m.workspace.on_dedicated_capacity = true;
            m.workspace.capacity_id = Some(cap.clone());
            m.is_refreshable = Some(true);
            m.target_storage_mode = Some("PremiumFiles".into());
            m.raw = serde_json::json!({
                "queryScaleOutSettings": { "autoSyncReadOnlyReplicas": true, "maxReadOnlyReplicas": -1 },
                "isOnPremGatewayRequired": false,
            });
        }
        f.models[0] = f.model.clone().unwrap();
        f.capacities.insert(
            cap.clone(),
            Capacity {
                id: cap,
                sku: Some("F64".into()),
                state: Some("Active".into()),
                region: Some("Brazil South".into()),
            },
        );
        let m = f.model.clone().unwrap();
        f.route(
            Method::Get,
            &format!("{}/refreshSchedule", m.path()),
            200,
            serde_json::from_str(SCHEDULE).unwrap(),
        );
        let got = read(&mut f, Some("Ventas")).await.unwrap();
        assert_eq!(got.version, "Power BI");
        assert_eq!(got.edition.as_deref(), Some("Fabric F64"));
        assert!(got.notes.iter().any(|n| n.contains("tenantsettings")));
        assert_eq!(
            find(&got, SCOPE_SERVER, "capacity.sku").value.as_deref(),
            Some("F64")
        );
        assert!(find(&got, SCOPE_SERVER, "capacity.region").read_only);
        let level = find(&got, SCOPE_DATABASE, "compatibility_level");
        assert_eq!(level.value.as_deref(), Some("1601"));
        assert!(level.read_only);
        assert_eq!(
            find(&got, SCOPE_DATABASE, "target_storage_mode")
                .value
                .as_deref(),
            Some("PremiumFiles")
        );
        assert_eq!(
            find(
                &got,
                SCOPE_DATABASE,
                "query_scale_out.max_read_only_replicas"
            )
            .value
            .as_deref(),
            Some("-1")
        );
        let days = find(&got, SCOPE_DATABASE, "refresh_schedule.days");
        assert_eq!(days.value.as_deref(), Some("Sunday,Friday,Saturday"));
        assert_eq!(days.kind.as_deref(), Some("list"));
        assert_eq!(
            find(&got, SCOPE_DATABASE, "refresh_schedule.time_zone")
                .value
                .as_deref(),
            Some("UTC")
        );
        assert!(find(&got, SCOPE_DATABASE, "configured_by").host_specific);
        let mut names: Vec<_> = got.settings.iter().map(|x| (&x.scope, &x.name)).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n);
    }

    #[tokio::test]
    async fn shared_capacity_and_what_cant_be_read() {
        // A Read + Build user on a Pro workspace: no schedule, no metadata
        // beyond its tier.
        let mut f = Fake::new();
        let got = read(&mut f, Some("Ventas")).await.unwrap();
        assert_eq!(got.edition.as_deref(), Some("Pro (capacidad compartida)"));
        assert_eq!(
            find(&got, SCOPE_SERVER, "workspace.on_dedicated_capacity")
                .value
                .as_deref(),
            Some("false")
        );
        assert!(
            got.notes
                .iter()
                .any(|n| n.contains("programación de actualización")),
            "{:?}",
            got.notes
        );
        // No model: notes only.
        let mut f = Fake::new();
        f.model = None;
        f.models.clear();
        let got = read(&mut f, Some("Otro")).await.unwrap();
        assert!(got.settings.is_empty());
        assert!(got.notes.iter().any(|n| n.contains("Elegí un modelo")));
    }
}
