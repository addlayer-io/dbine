// view=pivot[&set=loaded|partial|whole][&cut=1][&dropped=1][&fail=1][&slow=1][&scale=1][&theme=light]
//   The results pane's "Tabla dinámica" over 600 sales rows (region, year,
//   channel, amount). set=loaded: the whole result is loaded; set=partial:
//   cut with no run to read again (the loaded rows, marked partial);
//   set=whole: cut with a source, over a mocked pivot_aggregate (2,050 years
//   for the "Otros" note; &cut=1: groups_truncated, &dropped=1: groups
//   dropped past the client's memory cap (no totals), &fail=1: it fails,
//   &slow=1: it takes 30 s, to cancel it). &scale=1: settings with the
//   colour scale on.
import { h } from 'vue';
import ResultsPane from '../components/ResultsPane.vue';
import type { Cell, GroupStats, ResultColumn } from '../api/types';
import type { PivotSettings } from '../composables/pivotSettings';

/** Deterministic noise (no Math.random: screenshots stay the same). */
function prng(seed: number) {
  let s = seed >>> 0;
  return () => { s = (s * 1664525 + 1013904223) >>> 0; return s / 2 ** 32; };
}
const REGIONS = ['Norte', 'Sur', 'Centro', 'Cuyo', 'Patagonia', null];
const CHANNELS = ['web', 'tienda', 'teléfono'];

function sales(): { columns: ResultColumn[]; rows: Cell[][] } {
  const r = prng(11);
  const rows: Cell[][] = [];
  for (let i = 0; i < 600; i++) {
    const region = REGIONS[Math.floor(r() * REGIONS.length)];
    rows.push([region, 2021 + Math.floor(r() * 5), CHANNELS[Math.floor(r() * CHANNELS.length)], Math.round((200 + r() * 4800) * 100) / 100]);
  }
  return {
    columns: [{ name: 'region', type_name: 'varchar' }, { name: 'year', type_name: 'int4' }, { name: 'channel', type_name: 'varchar' }, { name: 'amount', type_name: 'numeric' }],
    rows,
  };
}

/** A fake pivot_aggregate (and cancel_query) for set=whole. */
function installPivotMock(params: URLSearchParams) {
  let cancelled: (() => void) | null = null;
  const invoke = async (cmd: string, args: { args: Record<string, unknown> }) => {
    if (cmd === 'cancel_query') { cancelled?.(); return null; }
    if (cmd !== 'pivot_aggregate') return null;
    await new Promise<void>((res, rej) => {
      const t = setTimeout(res, params.get('slow') ? 30_000 : 400);
      cancelled = () => { clearTimeout(t); rej({ kind: 'cancelled', message: 'cancelada' }); };
    });
    if (params.get('fail')) throw { kind: 'query', message: 'relation "ventas" does not exist' };
    const keys = args.args.keys as string[];
    const measures = args.args.measures as { column: string | null; func: string }[];
    const r = prng(5);
    const values = (base: number) => measures.map((m) => (m.func === 'count' ? Math.round(base / 100) : m.func === 'min' ? base / 40 : m.func === 'max' ? base / 2 : base));
    // Every key's values: the years past the 2,000 shown go to "Otros".
    const domain = (k: string) => (k === 'year' ? Array.from({ length: 2050 }, (_, i) => String(1000 + i)) : k === 'region' ? REGIONS : CHANNELS);
    const groups: GroupStats[] = [];
    const walk = (at: number, prefix: (string | null)[]) => {
      if (groups.length >= 30_000) return;
      if (at === keys.length) {
        const base = Math.round(1_000 + r() * 90_000);
        groups.push({ keys: prefix, n: Math.round(base / 100), values: values(base) });
        return;
      }
      for (const v of domain(keys[at])) walk(at + 1, [...prefix, v]);
    };
    walk(0, []);
    const dropped = !!params.get('dropped');
    return {
      groups, method: dropped ? 'client' : 'server', rows_scanned: params.get('cut') ? null : 1_284_310, rows_capped: false,
      groups_truncated: !!params.get('cut'), groups_dropped: dropped,
    };
  };
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = { transformCallback: () => 0, invoke };
}

export function pivotPreview(params: URLSearchParams) {
  if (params.get('theme') === 'light') {
    document.documentElement.classList.remove('dark');
    document.documentElement.classList.add('light');
  }
  const set = params.get('set') ?? 'loaded';
  if (set === 'whole') installPivotMock(params);
  const data = sales();
  const cut = set !== 'loaded';
  const shown = cut ? data.rows.slice(0, 200) : data.rows;
  const settings: PivotSettings | null = params.get('scale') || set === 'whole'
    ? { rows: ['region'], columns: set === 'whole' ? ['year'] : ['year', 'channel'], values: [{ column: 'amount', func: 'sum' }, { column: 'amount', func: 'avg' }], scale: !!params.get('scale') }
    : null;
  // The pane opens on the grid; the preview presses "Tabla dinámica".
  setTimeout(() => document.querySelector<HTMLButtonElement>('.rp-mode button:nth-child(4)')?.click(), 50);
  return h('div', { style: `width: ${params.get('w') ?? 1200}px; height: ${params.get('h') ?? 640}px; display: flex; flex-direction: column; background: var(--ide-editor)` }, [
    h(ResultsPane, {
      running: false, title: 'ventas',
      outcome: { results: [{ columns: data.columns, rows: shown, total_rows: cut ? 1_284_310 : shown.length, truncated: cut, rows_affected: null }], messages: [], error: null, elapsed_ms: 21, plans: [] },
      source: set === 'whole' ? { connectionId: 'x', database: 'ventas', sql: 'SELECT region, year, channel, amount FROM ventas' } : null,
      pivotSettings: settings,
    }),
  ]);
}
