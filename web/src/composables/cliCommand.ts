import type { CliCommandStatus } from '../api/cliCommand';

/** The one action Settings offers for the `dbine` command, or none. */
export type CliAction = 'install' | 'update' | 'remove';

/** Install when there is no link, update a link to another copy, remove
 *  this copy's; nothing for another program, a copy that can't be linked,
 *  or a system whose installer does it. */
export function cliAction(s: CliCommandStatus): CliAction | null {
  if (!s.supported || s.blocked) return null;
  switch (s.state) {
    case 'missing': return 'install';
    case 'other_copy': return 'update';
    case 'current': return 'remove';
    default: return null;
  }
}
