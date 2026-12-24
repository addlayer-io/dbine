import { ElMessageBox } from 'element-plus';
import { confirmBox } from './confirm';
import { api, errorKind, type CommandErrorShape } from '../api/client';
import type { OnConnectApproval, OnConnectAsk, OnConnectVar } from '../api/types';
import { t } from '../i18n';

// The two questions a connection's "On connect" setup can ask when it
// connects (docs/connections.md#on-connect): confirm a setup that came from
// outside this computer (`on_connect_approval`; the dialog shows the exact
// text, and the confirmation is bound to it), and type the values of the
// variables asked every time (`on_connect_values`; kept in memory until
// disconnecting).

/** The setup to confirm of an `on_connect_approval` error, else null. */
export function onConnectApprovalOf(e: unknown): OnConnectApproval | null {
  if (errorKind(e) !== 'on_connect_approval') return null;
  const a = (e as CommandErrorShape).on_connect;
  return a && typeof a === 'object' && typeof a.text === 'string' ? a : null;
}

/** The variables to ask for of an `on_connect_values` error, else null. */
export function onConnectAskOf(e: unknown): OnConnectAsk | null {
  if (errorKind(e) !== 'on_connect_values') return null;
  const a = (e as CommandErrorShape).ask;
  return a && typeof a === 'object' && Array.isArray(a.names) ? a : null;
}

function escape(s: string): string {
  return s.replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]!);
}

function varLine(name: string, v: OnConnectVar): string {
  const from = v.from === 'env' ? t('connection:onConnect.from.env', { name: v.name }) : t(`connection:onConnect.from.${v.from}`);
  return `<div><code>\${${escape(name)}}</code> — ${escape(from)}</div>`;
}

/**
 * Show the setup that would run and, if the user confirms it, record the
 * confirmation. True when confirmed (the caller tries again).
 */
export async function askApproveOnConnect(e: unknown): Promise<boolean> {
  const a = onConnectApprovalOf(e);
  if (!a) return false;
  const vars = Object.entries(a.vars ?? {}).map(([n, v]) => varLine(n, v)).join('');
  try {
    await confirmBox(
      `<p>${escape(t('connection:onConnect.approval.body', { name: a.connection_name || '—' }))}</p>`
        + `<pre style="max-height:240px;overflow:auto;white-space:pre-wrap;word-break:break-all;user-select:all;font-size:12px">${escape(a.text)}</pre>`
        + (vars ? `<div style="margin-top:6px;font-size:12px">${vars}</div>` : '')
        + `<p style="margin-top:10px">${escape(t('connection:onConnect.approval.warning'))}</p>`,
      t('connection:onConnect.approval.title'),
      {
        confirmButtonText: t('connection:onConnect.approval.confirm'),
        cancelButtonText: t('common:cancel'),
        dangerouslyUseHTMLString: true,
        type: 'warning',
        // No button focused: Enter doesn't confirm it by accident.
        autofocus: false,
      },
    );
  } catch {
    return false;
  }
  await api.approveOnConnect(a.connection_id, a.text, a.vars ?? {});
  return true;
}

/**
 * Ask the values of the variables set to "ask every time", one by one, and
 * hand them to the backend for this run. True when all were typed (the
 * caller tries again).
 */
export async function askOnConnectValues(e: unknown): Promise<boolean> {
  const a = onConnectAskOf(e);
  if (!a || !a.names.length) return false;
  const values: Record<string, string> = {};
  for (const name of a.names) {
    try {
      const { value } = await ElMessageBox.prompt(
        t('connection:onConnect.ask.body', { name: a.connection_name || '—', variable: `\${${name}}` }),
        t('connection:onConnect.ask.title'),
        {
          inputType: 'password',
          confirmButtonText: t('common:connect'),
          cancelButtonText: t('common:cancel'),
          inputValidator: (v: string) => !!v || t('connection:onConnect.ask.empty'),
        },
      );
      values[name] = value;
    } catch {
      return false;
    }
  }
  await api.setOnConnectValues(a.connection_id, values);
  return true;
}
