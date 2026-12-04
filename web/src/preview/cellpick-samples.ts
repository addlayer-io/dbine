// view=cellpick[&nolookup=1][&billed=1]: an editable grid of `pedidos` whose
// cell editor offers a foreign key's rows (`cliente_id` → clientes, 120 rows;
// `region` + `sucursal` → sucursales(region, num)) and an enum's or a SET's
// values (`estado`, `permisos`). The hints arrive 100 ms after the first edit,
// as ResultsPane builds them. The lookup stands in for `lookup_rows`: it
// filters by label, ignoring case, after 150 ms (`window.__pvLookupCalls`
// lists its searches); &nolookup=1 answers null (an engine without it),
// &billed=1 marks the engine's metadata as billed. The edits show under the grid.
import { h, reactive, shallowRef } from 'vue';
import ResultGrid from '../components/ResultGrid.vue';
import type { Cell, LookupRow, ResultColumn } from '../api/types';
import type { ColumnDef, TableSchema } from '../api/schema-types';
import { findTable, linksFor } from '../composables/fkJump';
import { cellHints, type CellHint, type LookupHint } from '../composables/cellPicker';

const col = (name: string, data_type: string, nullable: boolean, enum_values?: string[]): ColumnDef => ({
  name, data_type, nullable, default_value: null, auto_increment: false, comment: null, options: {}, ...(enum_values ? { enum_values } : {}),
});
const table = (name: string, columns: ColumnDef[], key: string[], extra: Partial<TableSchema> = {}): TableSchema => ({
  kind: 'table', schema: 'dbo', name, columns, primary_key: { name: null, columns: key }, foreign_keys: [], indexes: [], comment: null, options: {}, ...extra,
});

const tables: TableSchema[] = [
  table('pedidos', [
    col('id', 'int', false), col('cliente_id', 'int', true), col('sucursal', 'int', true), col('region', 'varchar(10)', true),
    col('estado', "enum('nuevo','pago','anulado')", false, ['nuevo', 'pago', 'anulado']), col('permisos', "set('r','w','x')", true, ['r', 'w', 'x']),
  ], ['id'], {
    foreign_keys: [
      { name: 'fk_pedidos_clientes', columns: ['cliente_id'], ref_schema: 'dbo', ref_table: 'clientes', ref_columns: ['id'], on_delete: null, on_update: null },
      { name: 'fk_pedidos_sucursales', columns: ['region', 'sucursal'], ref_schema: 'dbo', ref_table: 'sucursales', ref_columns: ['region', 'num'], on_delete: null, on_update: null },
    ],
  }),
  table('clientes', [col('id', 'int', false), col('nombre', 'varchar(80)', false)], ['id']),
  table('sucursales', [col('region', 'varchar(10)', false), col('num', 'int', false), col('nombre', 'varchar(40)', true)], ['region', 'num']),
];
const NAMES: Record<number, string> = { 12: 'Cliente 12 Ana', 47: 'Cliente 47 ANA', 95: 'Cliente 95 Mariana' };
const data: Record<string, Cell[][]> = {
  clientes: Array.from({ length: 120 }, (_, i) => [i + 1, NAMES[i + 1] ?? `Cliente ${i + 1}`]),
  sucursales: [['norte', 1, 'Norte 1'], ['norte', 2, 'Norte 2'], ['sur', 1, 'Sur 1'], ['sur', 3, 'Sur 3']],
};

const columns: ResultColumn[] = [
  { name: 'id', type_name: 'int' }, { name: 'cliente_id', type_name: 'int' }, { name: 'sucursal', type_name: 'int' },
  { name: 'region', type_name: 'varchar' }, { name: 'estado', type_name: 'enum' }, { name: 'permisos', type_name: 'set' },
];
const rows: Cell[][] = [[1001, 17, 3, 'sur', 'nuevo', 'w'], [1002, null, 1, 'norte', 'pago', 'r,w'], [1003, 4, 1, 'sur', 'anulado', '']];

const edits = reactive<Record<number, Record<number, Cell>>>({});
const hints = shallowRef<Record<number, CellHint> | null>(null);

const pv = window as unknown as { __pvLookupCalls?: string[] };
const compare = (a: Cell, b: Cell) => (typeof a === 'number' && typeof b === 'number' ? a - b : String(a).localeCompare(String(b)));

/** `lookup_rows` over the rows above: ordered by the key, the label containing the search, ignoring case. */
async function lookup(hint: LookupHint, search: string, noLookup: boolean): Promise<LookupRow[] | null> {
  (pv.__pvLookupCalls ??= []).push(`${hint.link.table.name}:${search}`);
  await new Promise((r) => setTimeout(r, 150));
  if (noLookup) return null;
  const t = findTable(tables, hint.link.table)!;
  const at = (name: string) => t.columns.findIndex((c) => c.name === name);
  const keys = hint.keyColumns.map(at);
  const label = hint.label ? at(hint.label) : -1;
  const q = search.toLowerCase();
  return (data[t.name] ?? [])
    .filter((r) => !q || label < 0 || String(r[label] ?? '').toLowerCase().includes(q))
    .sort((a, b) => keys.reduce((d, k) => d || compare(a[k], b[k]), 0))
    .slice(0, 50)
    .map((r) => ({ key: keys.map((k) => r[k]), label: label < 0 ? null : (r[label] as string | null) }));
}

export function cellPickPreview(params: URLSearchParams) {
  const noLookup = params.get('nolookup') === '1';
  const billed = params.get('billed') === '1';
  const pedidos = tables[0];
  // As ResultsPane: the hints are built on the first edit.
  const onEditStart = () => {
    if (hints.value) return;
    setTimeout(() => {
      const links = linksFor(tables, pedidos, columns.map((c) => c.name));
      hints.value = cellHints({
        table: pedidos, columns: columns.map((c) => c.name), source: (n) => n, links,
        parentOf: (l) => findTable(tables, l.table), dialect: 'mysql', billed,
      });
    }, 100);
  };
  return h('div', { style: 'flex: 1; min-height: 0; display: flex; flex-direction: column; background: var(--ide-editor)' }, [
    h('div', { style: 'height: 440px; display: flex; flex-direction: column' }, [h(ResultGrid, {
      columns, rows, editable: true, edits: { ...edits },
      cellHints: hints.value,
      lookup: (hint: LookupHint, search: string) => lookup(hint, search, noLookup),
      onEditStart,
      onEdit: (r: number, c: number, v: Cell | undefined) => {
        const set = (edits[r] ??= {});
        if (v === undefined) delete set[c]; else set[c] = v;
        if (!Object.keys(set).length) delete edits[r];
      },
    })]),
    h('pre', { id: 'pv-edits', style: 'flex: 1; margin: 0; overflow: auto; padding: 6px 10px; font-size: 11px; border-top: 1px solid var(--nm-border); color: var(--nm-text)' },
      JSON.stringify(edits)),
  ]);
}
