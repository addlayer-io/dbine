// Sample data for dev-preview.html?view=configcompare: a production and a
// development PostgreSQL whose settings drifted (memory in other units, a
// boolean written differently, a restart pending, a secret, the host's own
// port and paths), their extensions, and one saved snapshot.
import type { ConfigSnapshot, ServerSettings, Setting } from '../api/settings';

const s = (name: string, value: string | null, extra: Partial<Setting> = {}): Setting =>
  ({ scope: 'server', name, value, category: 'Resource Usage / Memory', restart: false, ...extra });

const common: Setting[] = [
  s('max_connections', '200', { kind: 'integer', category: 'Connections and Authentication', restart: true, default: '100', source: 'configuration file', description: 'Sets the maximum number of concurrent connections.' }),
  s('fsync', 'on', { kind: 'bool', category: 'Write-Ahead Log / Settings', default: 'on', source: 'default', description: 'Forces synchronization of updates to disk.' }),
  s('server_version', '16.4', { read_only: true, category: 'Preset Options', restart: null, description: 'Shows the server version.' }),
  s('data_directory', '/var/lib/postgresql/16/main', { host_specific: true, category: 'File Locations', restart: true }),
];

const prod: ServerSettings = {
  version: '16.4', edition: null, notes: [],
  settings: [
    ...common,
    s('work_mem', '65536', { unit: 'kB', kind: 'integer', default: '4096', source: 'configuration file', description: 'Sets the maximum memory to be used for query workspaces.' }),
    s('shared_buffers', '524288', { unit: '8kB', kind: 'integer', restart: true, default: '16384', source: 'configuration file', description: 'Sets the number of shared memory buffers used by the server.' }),
    s('random_page_cost', '1.1', { kind: 'real', category: 'Query Tuning / Planner Cost Constants', default: '4', source: 'ALTER SYSTEM' }),
    s('jit', 'off', { kind: 'bool', category: 'Query Tuning / Other Planner Options', default: 'on', source: 'ALTER SYSTEM' }),
    s('shared_preload_libraries', 'pg_stat_statements,auto_explain', { kind: 'list', category: 'Client Connection Defaults / Shared Library Preloading', restart: true, source: 'configuration file' }),
    s('primary_conninfo', null, { hash: '4f1c…', category: 'Replication / Standby Servers', restart: false }),
    s('port', '5432', { kind: 'integer', host_specific: true, category: 'Connections and Authentication', restart: true }),
    { scope: 'database', name: 'search_path', value: '"$user", public, ventas', source: 'ALTER DATABASE', kind: 'list' },
  ],
  extensions: [
    { scope: 'database', name: 'plpgsql', version: '1.0', kind: 'extension' },
    { scope: 'database', name: 'pg_stat_statements', version: '1.10', kind: 'extension' },
    { scope: 'database', name: 'vector', version: '0.8.0', kind: 'extension' },
  ],
};

const dev: ServerSettings = {
  version: '16.6', edition: null, notes: ['No se pudieron leer los ALTER DATABASE … SET de la base: permiso denegado para la tabla pg_db_role_setting'],
  settings: [
    ...common.map((x) => (x.name === 'fsync' ? { ...x, value: 'true' } : x)),
    s('work_mem', '64MB', { kind: 'string', default: '4096', source: 'configuration file' }),
    s('shared_buffers', '16384', { unit: '8kB', kind: 'integer', restart: true, pending_restart: true, default: '16384', source: 'configuration file' }),
    s('random_page_cost', '4', { kind: 'real', category: 'Query Tuning / Planner Cost Constants', default: '4', source: 'default' }),
    s('jit', 'on', { kind: 'bool', category: 'Query Tuning / Other Planner Options', default: 'on', source: 'default' }),
    s('shared_preload_libraries', 'pg_stat_statements', { kind: 'list', category: 'Client Connection Defaults / Shared Library Preloading', restart: true, source: 'configuration file' }),
    s('primary_conninfo', null, { hash: '9ab2…', category: 'Replication / Standby Servers', restart: false }),
    s('port', '5433', { kind: 'integer', host_specific: true, category: 'Connections and Authentication', restart: true }),
    s('log_min_duration_statement', '250', { unit: 'ms', kind: 'integer', category: 'Reporting and Logging / When to Log', default: '-1', source: 'configuration file' }),
  ],
  extensions: [
    { scope: 'database', name: 'plpgsql', version: '1.0', kind: 'extension' },
    { scope: 'database', name: 'pg_stat_statements', version: '1.10', kind: 'extension' },
    { scope: 'database', name: 'vector', version: '0.7.4', kind: 'extension' },
    { scope: 'database', name: 'hstore', version: '1.8', kind: 'extension' },
  ],
};

const snapshots: ConfigSnapshot[] = [
  { id: 's1', name: 'Producción antes del upgrade', taken_at: '2026-11-30T10:00:00Z', connection: 'Producción · ventas', driver: 'postgres', database: 'ventas', settings: prod },
];

/** The configuration commands of the preview (null: not one of them). */
export function configCompareMock(cmd: string, a?: { args?: Record<string, unknown> }): unknown {
  const args = a?.args ?? {};
  if (cmd === 'server_settings') return args.connection_id === 'c2' ? dev : prod;
  if (cmd === 'settings_script') {
    const c = args.changes as { settings: { name: string; value: string | null }[]; extensions: { name: string; action: string }[] };
    return {
      statements: [
        ...c.settings.map((x) => (x.value === null ? `ALTER SYSTEM RESET "${x.name}"` : `ALTER SYSTEM SET "${x.name}" = '${x.value}'`)),
        'SELECT pg_catalog.pg_reload_conf()',
        ...c.extensions.map((e) => `-- ${e.action} ${e.name}`),
      ],
      warnings: ['Necesitan reiniciar el servidor para tomar efecto: shared_buffers.'],
    };
  }
  if (cmd === 'sealed_get') return { available: true, value: JSON.stringify(snapshots) };
  if (cmd === 'sealed_set') return true;
  return undefined;
}
