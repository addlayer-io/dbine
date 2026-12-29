import type { StatementPlan, TopStatement, TopView } from '../api/topStatements';
import { samplePlans } from './samples';

/** view=monitor, "Consultas costosas": one that got worse with another plan. */
const NOW = Date.now();

function st(id: string, text: string, runs: number, mean: number, reads: number, more: Partial<TopStatement> = {}): TopStatement {
  return {
    id, text, database: 'ventas', runs, total_ms: runs * mean, max_ms: mean * 7, p95_ms: null, cpu_ms: runs * mean * 0.7,
    rows: runs * 12, logical_reads: runs * reads, physical_reads: runs * reads * 0.02, rows_examined: null,
    last_run: NOW - 90_000, waits: [], plans: [], worse: null, ...more,
  };
}

export function sampleTopStatements(): TopView {
  return {
    source: 'Query Store',
    support: { window: true, waits: true, plans: true, force_plan: true },
    notes: [], from: NOW - 86_400_000, to: NOW, totals: false, compared: true, saved: true, hidden: 12,
    statements: [
      st('42', "SELECT p.id, p.fecha, c.nombre, SUM(l.cantidad * l.precio) AS total\nFROM pedidos p\nJOIN clientes c ON c.id = p.cliente_id\nJOIN lineas l ON l.pedido_id = p.id\nWHERE p.estado = @estado\nGROUP BY p.id, p.fecha, c.nombre", 1840, 412, 106_366, {
        waits: [
          { category: 'disk', name: 'Buffer IO', ms: 310_000 },
          { category: 'lock', name: 'Lock', ms: 96_000 },
          { category: 'cpu', name: 'CPU', ms: 21_000 },
        ],
        plans: [
          { id: '107', runs: 1602, total_ms: 720_000, logical_reads: 1602 * 121_000, last_used: NOW - 90_000, forced: false },
          { id: '88', runs: 238, total_ms: 38_080, logical_reads: 238 * 5_287, last_used: NOW - 70_000_000, forced: true },
        ],
        worse: { mean_ms: 160, reads: 5_287, plan_changed: true },
      }),
      st('7', 'UPDATE stock SET cantidad = cantidad - @n WHERE producto_id = @p', 91_200, 2.4, 14, {
        waits: [{ category: 'lock', name: 'Lock', ms: 41_000 }], worse: { mean_ms: 0.9, reads: 14, plan_changed: false },
      }),
      ...Array.from({ length: 22 }, (_, i) => st(String(200 + i), `SELECT * FROM reporte_${i + 1} WHERE fecha >= '2026-12-01'`, 40 + i, 120 / (i + 1), 900)),
    ],
  };
}

export const sampleStatementPlan = (): StatementPlan => ({
  plan: samplePlans[0],
  compiled_params: [{ name: '@estado', data_type: 'nvarchar(20)', value: "N'cerrado'" }],
  estimated_now: false,
});
