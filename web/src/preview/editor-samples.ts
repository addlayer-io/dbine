import type { DbObject } from '../api/types';
import { dbKey, objKey, useConnectionsStore } from '../stores/connections';
import { useTabsStore } from '../stores/tabs';

// view=query&sample=editor: the query editor over a PostgreSQL-like database
// with a few tables, to try ⌘/Ctrl+click, the unknown-name warnings, the
// parameters dialog, the snippets and the smarter completion (`*` expansion,
// JOIN conditions from the foreign key pedidos.cliente_id → clientes.id,
// aliases, column lists, signature help and procedures) without a server.
// The last SQL "run" is kept in `window.__lastSql`. "Verificar sintaxis"
// (⌘⇧K) marks "pedidoz" (…&syntax=unsupported: an engine without the
// check), and the linter's parser marks the comma of a `select a, from t`
// typed in.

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

/** `syntax`/`syntax-server` findings, as the backend gives them. */
function syntaxFinding(rule: string, sql: string, start: number, near: string, detail: string) {
  const line = sql.slice(0, start).split('\n').length;
  return { rule, severity: 'error', start, end: start + near.length, line, params: { near, detail } };
}

/** A statement PostgreSQL's check prepares: a query or DML, past comments. */
const PREPARED = /^(?:\s|--[^\n]*\n|\/\*[\s\S]*?\*\/)*\(*\s*(select|with|insert|update|delete|merge|values|table)\b/i;

/** The script cut at each `;` (the driver's own units, `statements: false`). */
function splitUnits(sql: string) {
  const out: { text: string; start: number; end: number; line: number; kind: string; repeat: number }[] = [];
  let at = 0;
  for (const part of sql.split(';')) {
    const lead = part.length - part.trimStart().length;
    const text = part.trim();
    if (text) out.push({ text, start: at + lead, end: at + lead + text.length, line: sql.slice(0, at + lead).split('\n').length, kind: 'sql', repeat: 1 });
    at += part.length + 1;
  }
  return out;
}

installEditorSample.invoke = (cmd: string, args?: Record<string, unknown>): unknown => {
  const w = window as unknown as Record<string, unknown>;
  if (cmd === 'lint_script') {
    const sql = String(args?.sql ?? args?.text ?? '');
    // What the real parser says of a `select a, from t`, unless the `syntax` rule is off.
    const at = sql.indexOf('select a, from t');
    const syntax = at < 0 || args?.skip_syntax ? [] : [syntaxFinding('syntax', sql, at + 10, 'from', 'Expected: an expression, found: from')];
    return [...selectStars(sql), ...syntax].sort((x, y) => x.start - y.start);
  }
  if (cmd === 'function_catalog') return FUNCTIONS;
  if (cmd === 'routine_parameters') {
    const name = (args?.routine as { name: string }).name;
    return name === 'cerrar_mes' ? [{ params: [{ name: 'p_mes', data_type: 'date', mode: 'in', has_default: false }], returns: '' }] : [];
  }
  if (cmd === 'check_syntax') {
    if (new URLSearchParams(location.search).get('syntax') === 'unsupported') return { supported: false, findings: [], checked: [], skipped: [] };
    const sql = String(args?.sql ?? '');
    const at = sql.indexOf('pedidoz');
    return {
      supported: true,
      findings: at < 0 ? [] : [syntaxFinding('syntax-server', sql, at, 'pedidoz', 'syntax error at or near "pedidoz"')],
      // PostgreSQL's check prepares queries and DML; DDL isn't sent.
      checked: splitUnits(sql).filter((u) => PREPARED.test(u.text)).map(({ start, end, line }) => ({ start, end, line })),
      skipped: [],
    };
  }
  if (cmd === 'split_script' && !args?.statements) return splitUnits(String(args?.sql ?? ''));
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
