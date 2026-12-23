// AWS SSM and Kubernetes port forwards of a connection (docs/networking.md):
// their settings are the connection's options, `ssm.*` and `k8s.*`, and at
// most one way to the server (SSH tunnel, SSM, Kubernetes) is on. No secrets:
// the tools sign in with the user's AWS profile or kubeconfig.

export interface SsmValues {
  enabled: boolean;
  /** The managed node (`i-…`, `mi-…`). */
  target: string;
  profile: string;
  region: string;
}

export type K8sKind = 'service' | 'pod' | 'deployment';

export interface K8sValues {
  enabled: boolean;
  /** Empty: the kubeconfig's current context. */
  context: string;
  /** Empty: the context's namespace. */
  namespace: string;
  kind: K8sKind;
  name: string;
  /** Empty: the connection's port. */
  port: string;
}

export const SSM_EMPTY: SsmValues = { enabled: false, target: '', profile: '', region: '' };
export const K8S_EMPTY: K8sValues = { enabled: false, context: '', namespace: '', kind: 'service', name: '', port: '' };

export const SSM_LOCAL_DOC = 'AWS-StartPortForwardingSession';
export const SSM_REMOTE_DOC = 'AWS-StartPortForwardingSessionToRemoteHost';

/** The server part of a connection's host: `host`, `host:port`, `host,port`
 *  (SQL Server) or a URL. */
export function serverHost(host: string): string {
  let h = host.trim();
  const scheme = h.indexOf('://');
  if (scheme >= 0) {
    h = h.slice(scheme + 3).split(/[/?#]/)[0];
    const at = h.lastIndexOf('@');
    if (at >= 0) h = h.slice(at + 1);
  }
  if (h.startsWith('[')) return h.slice(1, h.indexOf(']') > 0 ? h.indexOf(']') : undefined);
  const m = /^([^:,]*)[:,]\d+$/.exec(h);
  return m ? m[1] : h;
}

/** `localhost`, `127.x.x.x`, `::1` or nothing: the managed node itself. */
export function isLoopback(host: string): boolean {
  const h = serverHost(host).toLowerCase();
  return h === '' || h === 'localhost' || h === '::1' || /^127(\.\d{1,3}){3}$/.test(h);
}

/** The SSM document the connection runs (the same choice as the backend's). */
export function ssmDocument(host: string): string {
  return isLoopback(host) ? SSM_LOCAL_DOC : SSM_REMOTE_DOC;
}

export function readSsm(o: Record<string, string>): SsmValues {
  return { enabled: o['ssm.enabled'] === 'true', target: o['ssm.target'] ?? '', profile: o['ssm.profile'] ?? '', region: o['ssm.region'] ?? '' };
}

export function readK8s(o: Record<string, string>): K8sValues {
  const kind = o['k8s.kind'];
  return {
    enabled: o['k8s.enabled'] === 'true',
    context: o['k8s.context'] ?? '',
    namespace: o['k8s.namespace'] ?? '',
    kind: kind === 'pod' || kind === 'deployment' ? kind : 'service',
    name: o['k8s.name'] ?? '',
    port: o['k8s.port'] ?? '',
  };
}

/** The settings into the options, only when on (off leaves nothing behind). */
export function writeSsm(s: SsmValues, options: Record<string, string>): void {
  if (!s.enabled) return;
  options['ssm.enabled'] = 'true';
  for (const k of ['target', 'profile', 'region'] as const) if (s[k].trim()) options[`ssm.${k}`] = s[k].trim();
}

export function writeK8s(k: K8sValues, options: Record<string, string>): void {
  if (!k.enabled) return;
  options['k8s.enabled'] = 'true';
  options['k8s.kind'] = k.kind;
  for (const f of ['context', 'namespace', 'name', 'port'] as const) if (k[f].trim()) options[`k8s.${f}`] = k[f].trim();
}

/** How a saved connection reaches its server, for its chip in the explorer. */
export function networkWay(o: Record<string, string> | undefined): 'ssh' | 'ssm' | 'k8s' | null {
  if (!o) return null;
  if (o['ssh.enabled'] === 'true') return 'ssh';
  if (o['ssm.enabled'] === 'true') return 'ssm';
  if (o['k8s.enabled'] === 'true') return 'k8s';
  return null;
}

/** Turning one way on turns the others off: `on` is the one just turned on. */
export function exclusive(on: 'ssh' | 'ssm' | 'k8s', ways: { ssh: { enabled: boolean }; ssm: { enabled: boolean }; k8s: { enabled: boolean } }): void {
  for (const w of ['ssh', 'ssm', 'k8s'] as const) if (w !== on) ways[w].enabled = false;
}
