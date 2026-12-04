import { reactive } from 'vue';
import type { ObjectRef, SkippedTable, ValueHit, ValueSearchArgs, ValueSearchResult } from '../api/types';
import type { SearchTab } from '../stores/tabs';
import { useConnectionsStore } from '../stores/connections';
import { useTabsStore } from '../stores/tabs';
import { pendingJumps } from '../composables/fkJump';
import { sampleDrivers } from './monitor-samples';

// view=valuesearch[&prod=0][&engine=redis][&mode=objects][&slow=1]: "Buscar en la
// base › Datos" over a fake backend. PostgreSQL connection "Producción ·
// ventas" tagged prod (&prod=0: dev); &engine=redis: a key-search engine.
// `search_values` answers table by table through `value-search-progress`:
// two tables with hits (one capped), a table skipped by time, a JSON hit.
// &slow=1 waits 1.5 s per table, to cancel. `window.__vs` exposes what the
// checks read: the args sent, the cancels, the tabs and the pending filters.

const params = new URLSearchParams(location.search);

const callbacks = new Map<number, (e: unknown) => void>();
const listeners = new Map<string, number[]>();
let n = 0;
function emit(event: string, payload: unknown) {
  for (const id of listeners.get(event) ?? []) callbacks.get(id)?.({ event, id: 0, payload });
}

const clients: ObjectRef = { kind: 'table', schema: 'public', name: 'clientes' };
const orders: ObjectRef = { kind: 'table', schema: 'sales', name: 'pedidos' };
const log: ObjectRef = { kind: 'table', schema: 'audit', name: 'log_eventos' };
const docs: ObjectRef = { kind: 'table', schema: 'public', name: 'documentos' };

function steps(a: ValueSearchArgs): { table: ObjectRef; hits: ValueHit[]; skipped?: SkippedTable; capped?: boolean }[] {
  const v = a.value;
  const long = `Nota del pedido: ${'texto de relleno '.repeat(6)}el cliente pidió factura a nombre de ${v} S.A. y entrega en ${'el depósito central '.repeat(5)}`;
  return [
    { table: clients, hits: [
      { table: clients, column: 'razon_social', kind: 'text', value: `${v} Corp`, whole: true, key: [{ column: 'id', value: 7 }] },
      { table: clients, column: 'email', kind: 'text', value: `compras@${v.toLowerCase()}.com.ar`, whole: true, key: [{ column: 'id', value: 12 }] },
      { table: clients, column: 'limite', kind: 'number', value: '1420', whole: true, key: [{ column: 'id', value: 12 }] },
    ] },
    { table: orders, capped: true, hits: Array.from({ length: 3 }, (_, i) => (
      { table: orders, column: 'observaciones', kind: 'text', value: `${long.slice(0, 190)}…`, whole: false, key: [{ column: 'pedido_id', value: 1000 + i }] }
    )) },
    { table: log, hits: [], skipped: { table: log, reason: 'time', message: 'omitida (tiempo)' } },
    { table: docs, hits: [
      { table: docs, column: 'payload', kind: 'json', value: `{"cliente":"<b>${v}</b>","items":3}`, whole: true, key: [] },
    ] },
  ];
}

const keyHits = (v: string): ValueHit[] => [
  { table: { kind: 'key', schema: null, name: 'cliente:7' }, column: 'razon_social', kind: 'text', value: `${v} Corp`, whole: true, key: [] },
  { table: { kind: 'key', schema: null, name: 'sesion:ab12' }, column: '', kind: 'text', value: `usuario=${v}`, whole: true, key: [] },
];

export const valueSearchTab = reactive<SearchTab>({
  id: 'sv', kind: 'search', connectionId: 'c1', database: 'ventas', preview: false,
  mode: params.get('mode') === 'objects' ? 'objects' : 'values',
});

export function installValueSearchPreview() {
  const redis = params.get('engine') === 'redis';
  const conns = useConnectionsStore();
  const tabs = useTabsStore();
  conns.drivers = redis
    ? [{ ...sampleDrivers[0], id: 'redis', name: 'Redis', language: 'redis', has_schemas: false,
      key_search: { syntax: 'glob', separator: ':', types: ['string', 'hash'], case_sensitive: true } }]
    : sampleDrivers;
  conns.list = [{
    id: 'c1', name: 'Producción · ventas', color: '#3794ff', folder_id: null, tags: params.get('prod') === '0' ? ['dev'] : ['prod'], save_password: true, updated_at: '',
    config: { driver: redis ? 'redis' : sampleDrivers[0].id, host: 'db-prod-01', port: 5432, database: 'ventas', username: 'app', password: null,
      encrypt: true, trust_server_certificate: false, read_only: false, options: {} },
  }];
  conns.live.c1 = { status: 'connected', serverVersion: redis ? 'Redis 7.4' : 'PostgreSQL 17', databases: ['ventas'], defaultDatabase: 'ventas', error: null };

  const probe = { args: [] as ValueSearchArgs[], cancels: [] as string[], tabs, pendingJumps };
  (window as unknown as Record<string, unknown>).__vs = probe;
  const cancelled = new Set<string>();
  const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

  (window as unknown as Record<string, unknown>).__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener: () => {} };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {
    transformCallback: (cb: (e: unknown) => void) => { const id = ++n; callbacks.set(id, cb); return id; },
    unregisterCallback: (id: number) => callbacks.delete(id),
    invoke: async (cmd: string, a?: Record<string, any>) => { // eslint-disable-line @typescript-eslint/no-explicit-any
      switch (cmd) {
        case 'plugin:event|listen': {
          const l = listeners.get(a!.event) ?? [];
          l.push(a!.handler);
          listeners.set(a!.event, l);
          return a!.handler;
        }
        case 'plugin:event|unlisten': return null;
        case 'list_schemas': return [{ name: 'public', system: false }, { name: 'sales', system: false }, { name: 'audit', system: false }];
        case 'cancel_query': {
          const sid = String(a!.args.session_id);
          probe.cancels.push(sid);
          cancelled.add(sid.replace(/^search:/, ''));
          return null;
        }
        case 'search_values': {
          const args = a!.args as ValueSearchArgs;
          probe.args.push(args);
          const id = args.search_id;
          const out: ValueSearchResult = { hits: [], tables: 0, searched: 0, skipped: [], capped: [], truncated: false, cancelled: false };
          if (redis) {
            await wait(300);
            out.hits = keyHits(args.value);
            out.tables = out.searched = 1;
            emit('value-search-progress', { search_id: id, done: 1, total: 1, hits: out.hits, skipped: null, capped: null });
            return out;
          }
          const all = steps(args);
          out.tables = all.length;
          emit('value-search-progress', { search_id: id, done: 0, total: all.length, hits: [], skipped: null, capped: null });
          for (const [i, s] of all.entries()) {
            await wait(params.get('slow') ? 1500 : 250);
            if (cancelled.has(id)) { out.cancelled = true; break; }
            out.hits.push(...s.hits);
            if (s.skipped) out.skipped.push(s.skipped);
            else out.searched++;
            if (s.capped) out.capped.push(s.table);
            emit('value-search-progress', { search_id: id, done: i + 1, total: all.length, hits: s.hits, skipped: s.skipped ?? null, capped: s.capped ? s.table : null });
          }
          return out;
        }
        default: throw { kind: 'preview', message: `"${cmd}" no está disponible en la vista previa` };
      }
    },
  };
}
