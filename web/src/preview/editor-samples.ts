import type { DbObject } from '../api/types';
import { dbKey, objKey, useConnectionsStore } from '../stores/connections';
import { useTabsStore } from '../stores/tabs';

// view=query&sample=editor: the query editor over a PostgreSQL-like database
// with a few tables, to try ⌘/Ctrl+click, the unknown-name warnings, the
// parameters dialog, the snippets and the smarter completion (`*` expansion,
// JOIN conditions from the foreign key pedidos.cliente_id → clientes.id,
// aliases, column lists, signature help and procedures) without a server.
// The last SQL "run" is kept in `window.__lastSql`.

export const EDITOR_SAMPLE_SQL = `-- ⌘/Ctrl+clic sobre un nombre abre la tabla
select c.nombre, c.emial, p.total
from public.clientes c
join pedidos p on p.cliente_id = c.id
where p.fecha >= :desde and c.nombre = :nombre;

select * from pedidoz;
`;

const OBJECTS: DbObject[] = [
  { kind: 'table', schema: 'public', name: 'clientes', parent: null },
  { kind: 'table', schema: 'public', name: 'pedidos', parent: null },
  { kind: 'view', schema: 'public', name: 'v_ventas', parent: null },
  { kind: 'function', schema: 'public', name: 'total_cliente', parent: null },
];
const COLUMNS: Record<string, string[]> = {
  clientes: ['id', 'nombre', 'email', 'alta'],
  pedidos: ['id', 'cliente_id', 'fecha', 'total'],
};
/** Types and comments for hovering a table's name (the popup with its columns). */
const TYPES: Record<string, string> = {
  id: 'bigint', cliente_id: 'bigint', nombre: 'character varying(120)', email: 'text', alta: 'timestamp with time zone',
  fecha: 'date', total: 'numeric(12,2)',
};
const COMMENTS: Record<string, string> = { email: 'Dirección de contacto; única por cliente', total: 'Con impuestos incluidos' };
const columnInfo = (name: string) => ({
  name, data_type: TYPES[name] ?? 'text', nullable: !['id', 'nombre', 'fecha'].includes(name), primary_key: name === 'id', auto_increment: false, default_value: null,
});

export function installEditorSample() {
  const conns = useConnectionsStore();
  conns.drivers = conns.drivers.map((d) => ({
    ...d,
    capabilities: { ...d.capabilities, foreign_keys: true },
    object_kinds: [
      { id: 'table', label: 'Tablas', has_columns: true, browsable: true, has_definition: true },
      { id: 'view', label: 'Vistas', has_columns: true, browsable: true, has_definition: true },
      { id: 'function', label: 'Funciones', has_columns: false, browsable: false, has_definition: true },
    ],
  }));
  const db = 'tenant-ventas';
  // …&lazy=1: nothing preloaded; the tab reads objects and columns from the
  // (fake) server, as it does in the app when the explorer hasn't.
  if (new URLSearchParams(location.search).get('lazy') === '1') {
    // …&lazy=1&offline=1: the connection isn't open yet either (a tab restored at startup).
    if (new URLSearchParams(location.search).get('offline') === '1') delete conns.live.c1;
    useTabsStore().tabs.push({ id: 'q', kind: 'query', connectionId: 'c1', database: db, queryId: 'q1', preview: false });
    return;
  }
  conns.objects[dbKey('c1', db)] = { status: 'ready', items: OBJECTS, error: null };
  conns.schemas[dbKey('c1', db)] = [{ name: 'public', system: false }];
  for (const [table, cols] of Object.entries(COLUMNS)) {
    conns.columns[objKey('c1', db, 'public', table)] = {
      status: 'ready', error: null,
      items: cols.map(columnInfo),
    };
  }
  // The query tab lives in the store, as in the app (its per-tab options are kept there).
  const tabs = useTabsStore();
  tabs.tabs.push({ id: 'q', kind: 'query', connectionId: 'c1', database: db, queryId: 'q1', preview: false });
  // Opening an object makes a tab: listed for a test to read.
  const w = window as unknown as Record<string, unknown>;
  w.__openedTabs = () => tabs.tabs.filter((t) => t.kind === 'object').map((t) => (t.kind === 'object' ? `${t.object.name}:${t.view}` : ''));
}

/** The catalog's user routines: a function and a procedure. */
const FUNCTIONS = [
  { name: 'total_cliente', kind: 'scalar', args: '(p_cliente bigint, p_desde date)', returns: 'numeric', description: '', schema: 'public' },
  { name: 'cerrar_mes', kind: 'procedure', args: '(p_mes date)', returns: '', description: '', schema: 'public' },
  { name: 'upper', kind: 'scalar', args: '(text)', returns: 'text', description: '', schema: '' },
];

/** `select-star` on each `*` right after `select` (what the backend's rule finds). */
function selectStars(sql: string) {
  return [...sql.matchAll(/\bselect\s+(\*)/gi)].map((m) => {
    const start = m.index! + m[0].length - 1;
    return { rule: 'select-star', severity: 'info', start, end: start + 1, line: sql.slice(0, start).split('\n').length, params: {} };
  });
}

installEditorSample.invoke = (cmd: string, args?: Record<string, unknown>): unknown => {
  const w = window as unknown as Record<string, unknown>;
  if (cmd === 'lint_script') return selectStars(String(args?.sql ?? args?.text ?? ''));
  if (cmd === 'function_catalog') return FUNCTIONS;
  if (cmd === 'routine_parameters') {
    const name = (args?.routine as { name: string }).name;
    return name === 'cerrar_mes' ? [{ params: [{ name: 'p_mes', data_type: 'date', mode: 'in', has_default: false }], returns: '' }] : [];
  }
  if (cmd === 'connect') return { server_version: 'PostgreSQL 16.4', databases: ['tenant-ventas', 'tenant-compras'], default_database: 'tenant-ventas' };
  if (cmd === 'list_database_objects') return { objects: OBJECTS, schemas: [{ name: 'public', system: false }] };
  if (cmd === 'get_columns') {
    const name = (args?.object as { name: string }).name;
    return (COLUMNS[name] ?? []).map(columnInfo);
  }
  if (cmd === 'database_schema') {
    return Object.entries(COLUMNS).map(([name, cols]) => ({
      kind: 'table', schema: 'public', name, primary_key: { name: `${name}_pkey`, columns: ['id'] }, indexes: [], checks: [], options: {},
      foreign_keys: name === 'pedidos'
        ? [{ name: 'pedidos_cliente_id_fkey', columns: ['cliente_id'], ref_schema: 'public', ref_table: 'clientes', ref_columns: ['id'], on_delete: null, on_update: null }]
        : [],
      comment: name === 'clientes' ? 'Clientes activos e históricos' : null,
      columns: cols.map((c) => ({ ...columnInfo(c), auto_increment: name === 'clientes' && c === 'id', comment: COMMENTS[c] ?? null, options: {} })),
    }));
  }
  if (cmd === 'execute_query') {
    w.__lastSql = args?.sql;
    return { results: [], messages: ['Ejecutado en la vista previa'], error: null, elapsed_ms: 3, plans: [], log: [], errors: [] };
  }
  if (cmd === 'plugin:event|listen') return 1;
  return null;
};
