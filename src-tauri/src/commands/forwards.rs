//! The connection form's AWS SSM and Kubernetes sections (forwards.rs,
//! docs/networking.md): what's installed, and the kubeconfig's contexts,
//! namespaces and targets for the pickers.

use crate::error::CommandResult;
use serde::{Deserialize, Serialize};

/// Whether `aws`, the Session Manager plugin and `kubectl` are installed.
#[tauri::command(rename_all = "camelCase")]
pub async fn network_tools() -> CommandResult<crate::forwards::Installed> {
    Ok(tokio::task::spawn_blocking(crate::forwards::installed)
        .await
        .unwrap_or_default())
}

#[derive(Serialize)]
pub struct KubeContexts {
    pub contexts: Vec<String>,
    pub current: Option<String>,
}

/// The kubeconfig's contexts and the current one.
#[tauri::command(rename_all = "camelCase")]
pub async fn kube_contexts() -> CommandResult<KubeContexts> {
    let (contexts, current) = crate::forwards::kube_contexts().await?;
    Ok(KubeContexts { contexts, current })
}

#[derive(Deserialize)]
pub struct KubeNamespacesArgs {
    #[serde(default)]
    pub context: String,
}

/// A context's namespaces (when the user may list them).
#[tauri::command(rename_all = "camelCase")]
pub async fn kube_namespaces(args: KubeNamespacesArgs) -> CommandResult<Vec<String>> {
    crate::forwards::kube_namespaces(&args.context).await
}

#[derive(Deserialize)]
pub struct KubeTargetsArgs {
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub namespace: String,
    pub kind: String,
}

/// The pods, services or deployments of a namespace.
#[tauri::command(rename_all = "camelCase")]
pub async fn kube_targets(args: KubeTargetsArgs) -> CommandResult<Vec<String>> {
    crate::forwards::kube_targets(&args.context, &args.namespace, &args.kind).await
}
