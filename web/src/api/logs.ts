import { invoke } from '@tauri-apps/api/core';

// Configuración › Logs (src-tauri/src/commands/logs.rs): DBine's own log
// files, read in pages from the end. The web side names a file, never a path.

export interface LogFile {
  name: string;
  size: number;
  /** Last write, milliseconds since the epoch. */
  modified: number | null;
  /** The file written last: the one the app is writing now. */
  current: boolean;
}

export type LogLevel = 'error' | 'warn' | 'info' | 'debug' | 'trace';

export interface LogEntry {
  /** Byte offset of the entry's first line in the file. */
  offset: number;
  ts: string | null;
  /** `null`: lines with no header, the continuation of an entry on another page. */
  level: LogLevel | null;
  target: string | null;
  /** `app`, `ui` or `driver:<package>`. */
  source: string;
  message: string;
  /** The entry exactly as in the file, every line. */
  raw: string;
}

export interface LogPage {
  entries: LogEntry[];
  /** The next older page ends here. */
  start: number;
  /** Follow from here. */
  end: number;
  size: number;
  /** The file is shorter than the offset asked for: read the tail again. */
  reset: boolean;
}

export const logsApi = {
  list: () => invoke<LogFile[]>('logs_list'),
  /** The tail (`before` absent) or the page that ends at `before`. */
  page: (file: string, before?: number) => invoke<LogPage>('logs_page', { args: { file, before } }),
  /** What the file got after `after` (follow mode). */
  since: (file: string, after: number) => invoke<LogPage>('logs_since', { args: { file, after } }),
  /** The whole file, or every file as a zip (`file` absent), to `path`. */
  export: (path: string, file?: string) => invoke<void>('logs_export', { args: { file, path } }),
  openFolder: () => invoke<void>('logs_open_folder'),
};
