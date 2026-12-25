import { invoke } from '@tauri-apps/api/core';

// The AWS SSM and Kubernetes sections of the connection form (src-tauri:
// commands/forwards.rs; docs/networking.md).

/** What's installed (`network_tools`). */
export interface NetworkTools {
  aws: boolean;
  ssm_plugin: boolean;
  kubectl: boolean;
  /** The Flathub build: none of them can run. */
  sandboxed: boolean;
}

export const forwardsApi = {
  tools: () => invoke<NetworkTools>('network_tools'),
  /** The kubeconfig's contexts and the current one. */
  kubeContexts: () => invoke<{ contexts: string[]; current: string | null }>('kube_contexts'),
  kubeNamespaces: (context: string) => invoke<string[]>('kube_namespaces', { args: { context } }),
  kubeTargets: (context: string, namespace: string, kind: string) =>
    invoke<string[]>('kube_targets', { args: { context, namespace, kind } }),
};
