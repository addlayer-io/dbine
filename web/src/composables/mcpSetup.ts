import type { McpClientSetup, McpSetupState } from '../api/mcp';

// Settings › MCP › How to connect: what each client's install bar offers.

/** The main button: install where it isn't, update where it's outdated,
 *  none where it's current or its file can't be read (copy and paste then). */
export function setupAction(s: Pick<McpClientSetup, 'state'> | undefined): 'install' | 'update' | null {
  if (!s) return null;
  const by: Record<McpSetupState, 'install' | 'update' | null> = {
    not_detected: 'install',
    not_installed: 'install',
    outdated: 'update',
    installed: null,
    malformed: null,
  };
  return by[s.state];
}

/** Whether there is an entry to remove. */
export function canRemove(s: Pick<McpClientSetup, 'state'> | undefined): boolean {
  return s?.state === 'installed' || s?.state === 'outdated';
}
