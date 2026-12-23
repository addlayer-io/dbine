import { h } from 'vue';
import ResultsPane from '../components/ResultsPane.vue';
import type { Cell, ColumnInfo, ResultColumn } from '../api/types';
import { commandForEvent, runCommand } from '../composables/commands';
import { dbKey, objKey, useConnectionsStore } from '../stores/connections';
import { sampleDrivers } from './monitor-samples';

// view=replace[&cut=1][&readonly=1]: find and replace over an editable
// table's result (PostgreSQL, key `id`). &cut=1: the grid has 300 of 2,000
// rows and "Reemplazar todo" reads the rest through a fake
// `read_whole_result`; &readonly=1: no table to edit, the replace row says
// why. Every `update_script` call (the code "Guardar" would run) is written
// to #pv-script, so a check can see the pending changes reach it.

const SHOWN = 300;
const TOTAL = 2000;

const columns: ResultColumn[] = [
  { name: 'id', type_name: 'int4' },
  { name: 'nombre', type_name: 'varchar(40)' },
  { name: 'ciudad', type_name: 'varchar(10)' },
  { name: 'email', type_name: 'text' },
  { name: 'saldo', type_name: 'numeric' },
  { name: 'notas', type_name: 'text' },
  { name: 'ref', type_name: 'uuid' },
  { name: 'foto', type_name: 'bytea' },
];

const info: ColumnInfo[] = columns.map((c) => ({
  name: c.name, data_type: c.type_name, nullable: c.name !== 'id', primary_key: c.name === 'id', auto_increment: false, default_value: null,
}));

const ciudades = ['Rosario', 'Córdoba', 'Mendoza', 'Salta'];

function row(i: number): Cell[] {
  return [
    i + 1,
    `Cliente ${i + 1}`,
    ciudades[i % 4],
    `cliente${i + 1}@ventas.com.ar`,
    (i * 37) % 1000,
    i % 5 === 0 ? null : `cliente de ${ciudades[i % 4]}`,
    `0000000${i % 10}-0000-4000-8000-000000000000`,
    i % 7 === 0 ? null : '\\x89504e47',
  ];
}

const all = Array.from({ length: TOTAL }, (_, i) => row(i));

export function installReplacePreview() {
  const conns = useConnectionsStore();
  conns.drivers = sampleDrivers;
  conns.list = [{
    id: 'c1', name: 'Ventas', color: '#3794ff', folder_id: null, tags: [], save_password: true, updated_at: '',
    config: { driver: 'postgres', host: 'localhost', port: 5432, database: 'tienda', username: 'app', password: null,
      encrypt: true, trust_server_certificate: false, read_only: false, options: {} },
  }];
  conns.live.c1 = { status: 'connected', serverVersion: '', databases: ['tienda'], defaultDatabase: 'tienda', error: null };
  conns.remember(dbKey('c1', 'tienda'), [{ kind: 'table', schema: 'public', name: 'clientes', parent: null }]);
  conns.columns[objKey('c1', 'tienda', 'public', 'clientes')] = { status: 'ready', items: info, error: null, at: Date.now() };
  // The app's global shortcuts, as App.vue runs them (⌥⌘F / Ctrl+H).
  window.addEventListener('keydown', (e) => {
    const id = commandForEvent(e, 'global');
    if (id && runCommand(id)) e.preventDefault();
  });
  const log = (id: string, text: string) => {
    const el = document.getElementById(id);
    if (el) el.textContent = text;
  };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    transformCallback: () => 0,
    invoke: async (cmd: string, a?: { args?: Record<string, unknown> }) => {
      if (cmd === 'update_script') {
        const changes = (a?.args?.changes as unknown[] | undefined) ?? [];
        log('pv-script', `update_script: ${changes.length} rows\n${JSON.stringify(changes.slice(0, 3))}`);
        return changes.length ? `-- ${changes.length} UPDATE` : '';
      }
      if (cmd === 'read_whole_result') {
        log('pv-whole', `read_whole_result ${JSON.stringify(a?.args)}`);
        await new Promise((r) => setTimeout(r, 300));
        return { result: { columns, rows: all.map((r) => [...r]), total_rows: TOTAL, truncated: false, rows_affected: null }, row_batches: 0 };
      }
      return null;
    },
  };
}

export function replacePreview(params: URLSearchParams) {
  const cut = params.get('cut') === '1';
  const readOnly = params.get('readonly') === '1';
  const rows = all.slice(0, SHOWN).map((r) => [...r]);
  return h('div', { style: 'flex: 1; min-height: 0; height: 100vh; display: flex; flex-direction: column; background: var(--ide-editor)' }, [
    h('div', { style: 'flex: 1; min-height: 0; display: flex; flex-direction: column' }, [h(ResultsPane, {
      running: false, title: 'clientes', dialect: 'postgres',
      source: { connectionId: 'c1', database: 'tienda', sql: 'select * from public.clientes' },
      editSource: readOnly ? null : { connectionId: 'c1', database: 'tienda', language: 'sql', target: { kind: 'table', schema: 'public', name: 'clientes' } },
      outcome: { results: [{ columns, rows, total_rows: cut ? TOTAL : SHOWN, truncated: cut, rows_affected: null }], messages: [], error: null, elapsed_ms: 18, plans: [] },
    })]),
    h('pre', { id: 'pv-whole', style: 'margin: 0; padding: 2px 10px; font-size: 11px; color: var(--nm-text)' }, ''),
    h('pre', { id: 'pv-script', style: 'height: 12vh; margin: 0; overflow: auto; padding: 6px 10px; font-size: 11px; border-top: 1px solid var(--nm-border); color: var(--nm-text)' }, ''),
  ]);
}
