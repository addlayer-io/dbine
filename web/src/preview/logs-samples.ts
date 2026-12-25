// Configuración › Logs over a fake backend, for `?view=logs`: two files, the
// tail with a panic's stack trace, a driver host's line and the UI's error;
// follow mode appends an entry every poll.
import type { LogEntry, LogPage } from '../api/logs';

const LINES = [
  '2026-12-24T13:58:01.120000Z  INFO dbine_lib: starting dbine state_path="…/dbine-state.sqlite"',
  '2026-12-24T13:58:02.004000Z  INFO dbine_plugin: [dbine-driver-oracle] instant client 23.6 loaded',
  '2026-12-24T13:58:03.511000Z  WARN dbine_lib::sync: sync failed error=no se pudo conectar con Google Drive',
  '2026-12-24T13:58:04.900000Z ERROR ui: TypeError: Cannot read properties of undefined (reading \'rows\')',
  '    at ResultGrid.vue:812',
  '    at callWithErrorHandling (runtime-core.esm-bundler.js:199)',
  '2026-12-24T13:58:05.020000Z DEBUG dbine_lib::commands::query: query finished elapsed_ms=41',
  '2026-12-24T13:58:06.100000Z [PANIC] panicked at crates/drivers/odbc/src/session.rs:412:9:',
  'called `Option::unwrap()` on a `None` value',
  '2026-12-24T13:58:07.300000Z  INFO dbine_lib::link: phone link connection (lan) accepted',
];

function parse(text: string, base: number): LogEntry[] {
  const out: LogEntry[] = [];
  let at = base;
  for (const line of text.split('\n')) {
    const m = /^(\S+Z)\s+(?:(TRACE|DEBUG|INFO|WARN|ERROR)|\[PANIC\])\s(?:([\w:]+): )?(.*)$/.exec(line);
    if (m) {
      const target = m[2] ? m[3] ?? null : 'panic';
      const message = m[4];
      const source = target === 'ui' ? 'ui' : target === 'dbine_plugin' ? `driver:${/^\[([^\]]+)\]/.exec(message)?.[1]}` : 'app';
      out.push({ offset: at, ts: m[1], level: (m[2]?.toLowerCase() ?? 'error') as LogEntry['level'], target, source, message, raw: line });
    } else if (out.length) {
      out[out.length - 1].raw += `\n${line}`;
    }
    at += line.length + 1;
  }
  return out;
}

export function installLogsPreview() {
  let text = LINES.join('\n');
  let n = 0;
  let cb = 0;
  const page = (from: number): LogPage => {
    const entries = parse(text.slice(from), from);
    return { entries, start: 0, end: text.length, size: text.length, reset: false };
  };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    transformCallback: () => ++cb,
    unregisterCallback: () => {},
    invoke: async (cmd: string, payload?: { args?: { after?: number } }) => {
      if (cmd === 'logs_list') {
        return [
          { name: 'app.log.2026-12-24', size: 265031, modified: Date.parse('2026-12-24T13:58:07Z'), current: true },
          { name: 'app.log.2026-12-23', size: 63319, modified: Date.parse('2026-12-23T20:15:00Z'), current: false },
          { name: 'app.log', size: 2145, modified: Date.parse('2026-09-28T18:22:15Z'), current: false },
        ];
      }
      if (cmd === 'logs_page') return page(0);
      if (cmd === 'logs_since') {
        const after = payload?.args?.after ?? text.length;
        n += 1;
        text += `\n2026-12-24T13:59:${String(n % 60).padStart(2, '0')}.000000Z  INFO dbine_lib::awake: still here ${n}`;
        const p = page(after + 1);
        return { ...p, start: after };
      }
      return null;
    },
  };
}
