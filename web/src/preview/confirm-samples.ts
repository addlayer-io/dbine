// Development only: the editor's run confirmation (RunConfirmDialog) with
// sample rows, for dev-preview.html?view=confirmrun&mode=production|destructive.
import { h } from 'vue';
import RunConfirmDialog from '../components/RunConfirmDialog.vue';
import { confirmRows } from '../composables/runConfirm';
import type { ConfirmItem } from '../api/types';

const SCRIPT = `-- Limpieza de pedidos viejos
UPDATE pedidos SET estado = 'archivado'
 WHERE fecha < '2025-01-01';
DROP TABLE pedidos_tmp;
SELECT count(*) FROM pedidos;`;

/** Offsets (UTF-16) into SCRIPT, as execute_query answers them. */
function item(keyword: string, text: string, line: number, destructive: boolean): ConfirmItem {
  const start = SCRIPT.indexOf(text);
  return { keyword, start, end: start + text.length, line, destructive };
}

export function confirmRunPreview(params: URLSearchParams) {
  const mode = params.get('mode') === 'destructive' ? 'destructive' : 'production';
  const items = mode === 'production'
    ? [
      item('UPDATE', "UPDATE pedidos SET estado = 'archivado'\n WHERE fecha < '2025-01-01'", 2, false),
      item('DROP', 'DROP TABLE pedidos_tmp', 4, true),
    ]
    : [item('DROP', 'DROP TABLE pedidos_tmp', 4, true)];
  return h(RunConfirmDialog, {
    open: true,
    mode,
    where: 'Producción · ventas › ventas',
    rows: confirmRows(SCRIPT, items, null),
    onAnswer: (ok: boolean, quiet: boolean) => console.log('answer', ok, quiet),
  });
}
