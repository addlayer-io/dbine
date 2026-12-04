import { invoke } from '@tauri-apps/api/core';

// The `dbine` command in the terminal (src-tauri/src/cli/install.rs,
// docs/cli.md): on macOS, a link at /usr/local/bin/dbine to this copy.

/** What is at the link: nothing, a link to this copy, a link to another
 *  copy of DBine, or another program (never replaced). */
export type CliLinkState = 'missing' | 'current' | 'other_copy' | 'foreign';

export interface CliCommandStatus {
  /** Only macOS installs it from here; the other systems' installers do. */
  supported: boolean;
  link: string;
  /** This copy's executable. */
  app: string;
  state: CliLinkState;
  /** Why this copy can't be linked (a disk image, a temporary copy, a
   *  development build), in Spanish. */
  blocked: string | null;
}

export const cliCommandApi = {
  status: () => invoke<CliCommandStatus>('cli_command_status'),
  /** Creates or updates the link; macOS may ask for an administrator. */
  install: () => invoke<CliCommandStatus>('cli_command_install'),
  /** Removes the link when it is DBine's. */
  uninstall: () => invoke<CliCommandStatus>('cli_command_uninstall'),
};
