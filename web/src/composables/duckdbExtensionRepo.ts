// Settings › General › "Repositorio de extensiones de DuckDB": where the
// DuckDB instances DBine opens itself (results store, data compare,
// DataFrame SQL, the Python export) download their extensions from
// (docs/results-store.md › Extension repository). The backend checks the value again before keeping it
// (src-tauri/src/local_duckdb.rs, `valid_extension_repository`): this is the
// same rule, so the field can say what's wrong before saving.

/** The setting's key (`EXTENSION_REPOSITORY_SETTING` in Rust). */
export const DUCKDB_EXTENSION_REPOSITORY_SETTING = 'duckdb.extensionRepository';

/** What an empty value means: DuckDB's own repository. */
export const DUCKDB_DEFAULT_EXTENSION_REPOSITORY = 'http://extensions.duckdb.org';

/**
 * Whether `value` (already trimmed) is an http(s) address with a host, or a
 * local folder with its full path (`/…`, `C:\…`, `\\server\…`), with no
 * control characters. Empty is valid: DuckDB's own repository.
 */
export function validExtensionRepository(value: string): boolean {
  const v = value.trim();
  if (!v) return true;
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f-\u009f]/.test(v)) return false;
  const lower = v.toLowerCase();
  const rest = lower.startsWith('https://') ? lower.slice(8) : lower.startsWith('http://') ? lower.slice(7) : null;
  if (rest !== null) {
    const host = rest.split(/[/?#]/)[0];
    return host.length > 0 && !/\s/.test(rest);
  }
  if (v.includes('://')) return false;
  return v.startsWith('/') || v.startsWith('\\\\') || /^[A-Za-z]:[\\/]/.test(v);
}

/** The value to store: trimmed, `null` when empty (back to DuckDB's own). */
export function extensionRepositoryValue(value: string): string | null {
  const v = value.trim();
  return v ? v : null;
}
