// What a delete takes with it (docs/delete-preview.md): the grid's "Guardar"
// dialog asks `delete_preview` for the foreign keys that point at the rows
// marked for deletion and shows them as a small tree. These helpers turn the
// answer into rows and texts, and find the child rows a first-level key
// reaches so the user can open them filtered (the FK jump's way). No Vue or
// Tauri imports, so node:test can load it.
import type { Cell, DeletePreview, ImpactNode, ObjectRef } from '../api/types';
import type { FkLink } from './fkJump';
import type { ColumnFilter } from './gridFilter';

/** A node of the tree as one row of the dialog. */
export interface ImpactRow {
  node: ImpactNode;
  /** 0 for the keys that point at the deleted rows themselves. */
  depth: number;
  /** Stable within one answer (for `v-for`). */
  id: string;
}

/** The tree depth first, each node right before what it takes with it. */
export function impactRows(items: ImpactNode[], depth = 0, prefix = ''): ImpactRow[] {
  return items.flatMap((node, i) => {
    const id = `${prefix}${i}`;
    return [{ node, depth, id }, ...impactRows(node.children, depth + 1, `${id}.`)];
  });
}

/** `schema.name`, or `name` alone. */
export function tableLabel(t: ObjectRef): string {
  return t.schema ? `${t.schema}.${t.name}` : t.name;
}

/** The i18n key (namespace `applyEdits`) and values of a node's text. */
export function impactText(n: ImpactNode): { key: string; values: Record<string, unknown> } {
  if (n.rows === null) {
    return n.error !== null ? { key: 'applyEdits:impact.failed', values: { error: n.error || '—' } } : { key: 'applyEdits:impact.notCounted', values: {} };
  }
  const count = n.rows;
  const columns = n.columns.join(', ');
  switch (n.action) {
    case 'cascade': return { key: 'applyEdits:impact.cascade', values: { count } };
    case 'set_null': return { key: 'applyEdits:impact.setNull', values: { count, columns } };
    case 'set_default': return { key: 'applyEdits:impact.setDefault', values: { count, columns } };
    default: return { key: count ? 'applyEdits:impact.block' : 'applyEdits:impact.blockNone', values: { count } };
  }
}

/** The rule as SQL spells it, for the row's tag. */
export function actionLabel(a: ImpactNode['action']): string {
  switch (a) {
    case 'cascade': return 'CASCADE';
    case 'set_null': return 'SET NULL';
    case 'set_default': return 'SET DEFAULT';
    default: return 'NO ACTION';
  }
}

/** Rows deleted and rows changed below the deleted ones, all levels together. */
export function impactTotals(p: DeletePreview): { deleted: number; changed: number; blocking: number } {
  let deleted = 0;
  let changed = 0;
  for (const { node } of impactRows(p.items)) {
    if (node.action === 'cascade') deleted += node.rows ?? 0;
    else if (node.action !== 'block') changed += node.rows ?? 0;
  }
  return { deleted, changed, blocking: p.blocking };
}

/** Whether the preview has anything to show in the dialog. */
export function showsImpact(p: DeletePreview | null): boolean {
  return !!p && p.supported && (!p.enforced || p.items.length > 0);
}

const same = (a: string | null | undefined, b: string | null | undefined) => (a ?? '').toLowerCase() === (b ?? '').toLowerCase();

/**
 * The child table's column filters that show the rows a first-level key
 * reaches: its key columns equal to the deleted rows' referenced values (a
 * list of them for a one-column key; a key of several columns only for one
 * deleted row, the filters being per column). `children` are the grid's FK
 * links to the result's table (fkJump's `linksFor`), `rows` the deleted
 * rows' cells. Null where the grid can't say it with its filters.
 */
export function childFilters(node: ImpactNode, children: FkLink[], rows: Cell[][]): ColumnFilter[] | null {
  if (!rows.length || node.rows === 0) return null;
  const link = children.find((l) =>
    same(l.table.name, node.table.name)
    && (!l.table.schema || !node.table.schema || same(l.table.schema, node.table.schema))
    && l.otherColumns.length === node.columns.length
    && l.otherColumns.every((c, i) => same(c, node.columns[i])));
  if (!link) return null;
  if (link.cols.length === 1) {
    const seen = new Set<string>();
    const values: Cell[] = [];
    for (const r of rows) {
      const v = r[link.cols[0]];
      if (v === null || v === undefined) continue;
      const k = JSON.stringify(v);
      if (!seen.has(k)) { seen.add(k); values.push(v); }
    }
    if (!values.length) return null;
    return [{ column: link.otherColumns[0], op: values.length === 1 ? 'eq' : 'in', values }];
  }
  if (rows.length !== 1) return null;
  const values = link.cols.map((c) => rows[0][c]);
  if (values.some((v) => v === null || v === undefined)) return null;
  return link.otherColumns.map((column, i) => ({ column, op: 'eq', values: [values[i]] }));
}
