import { invoke } from '@tauri-apps/api/core';
import type { Plan } from './types';

// "Consultas costosas" (docs/top-queries.md): the statements that cost the
// server the most, over a period, and which got worse. Instants are epoch ms.

export interface TopStatementsSupport {
  window: boolean;
  waits: boolean;
  plans: boolean;
  force_plan: boolean;
}

export type TopOrder = 'total' | 'mean' | 'cpu' | 'reads' | 'runs';

export type WaitCategory = 'cpu' | 'disk' | 'lock' | 'memory' | 'parallelism' | 'network' | 'log' | 'other';

export interface StatementWait {
  category: WaitCategory;
  name: string;
  ms: number;
}

export interface UsedPlan {
  id: string;
  runs: number;
  total_ms: number;
  logical_reads: number | null;
  last_used: number | null;
  forced: boolean;
}

export interface TopStatement {
  id: string;
  text: string;
  database: string | null;
  runs: number;
  total_ms: number;
  max_ms: number | null;
  p95_ms: number | null;
  cpu_ms: number | null;
  rows: number | null;
  logical_reads: number | null;
  physical_reads: number | null;
  rows_examined: number | null;
  last_run: number | null;
  waits: StatementWait[];
  plans: UsedPlan[];
  /** It got worse than in the period before, per run. */
  worse: { mean_ms: number; reads: number | null; plan_changed: boolean } | null;
}

export interface TopView {
  source: string;
  support: TopStatementsSupport;
  notes: string[];
  from: number | null;
  to: number | null;
  /** A period was asked, with no earlier snapshot yet: the server's totals. */
  totals: boolean;
  compared: boolean;
  /** Snapshots are kept on this machine, not only in memory. */
  saved: boolean;
  /** How many statements left out only read the server's catalog. */
  hidden: number;
  statements: TopStatement[];
}

export interface PlanRef {
  statement: string;
  database: string | null;
  plan: string | null;
}

export interface StatementPlan {
  plan: Plan;
  compiled_params: { name: string; data_type: string | null; value: string }[];
  /** The engine kept no plan: this is what it would use now. */
  estimated_now: boolean;
}

export const topStatementsApi = {
  list: (connectionId: string, database: string, periodMs: number | null, orderBy: TopOrder, hideCatalog: boolean) =>
    invoke<TopView>('top_statements', {
      args: { connection_id: connectionId, database: database || null, period_ms: periodMs, order_by: orderBy, hide_catalog: hideCatalog },
    }),
  plan: (connectionId: string, which: PlanRef) =>
    invoke<StatementPlan>('top_statement_plan', { args: { connection_id: connectionId, which } }),
  /** The script that forces a plan, or lets go of it. Nothing runs it. */
  script: (connectionId: string, which: PlanRef, force: boolean) =>
    invoke<string>('top_statement_script', { args: { connection_id: connectionId, which, force } }),
};
