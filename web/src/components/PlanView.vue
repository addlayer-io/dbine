<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import type { Plan, PlanNode } from '../api/types';
import CodeEditor from './CodeEditor.vue';
import { saveBinaryFile, saveTextFile } from '../composables/files';
import { useTranslation } from 'i18next-vue';
import { locale } from '../i18n';
import { tb } from '../i18n/backend';
import { vKeyActivate } from '../composables/keyActivate';
import { api } from '../api/client';
import { newQuery } from '../composables/actions';
import { useConnectionsStore } from '../stores/connections';
import {
  ancestors, basisOf, category, edgePath, edgeWidth, estimatedTotal, findings, flame, flatten, inclusiveMs, layoutTree,
  maskPlan, misestimateOf, misestimates, NODE_H as H, NODE_W as W, nodeAt, nodeWarnings, operatorRows, rowsThrough,
  selfCost, selfMs, selfShare, severity, type Finding, type GroupBy, type Laid, type OpRow,
} from '../composables/planInsights';
import { diagramSvg, planHtml, type ExportFormat, type ReportText } from '../composables/planExport';

// Execution plan as an SSMS-style tree on a pannable, zoomable canvas:
// the statement on the left, the operators feeding it to the right, each
// parent centered on its children, arrows as thick as the rows through them
// and the costliest path highlighted. Drag to pan; pinch or ⌘/Ctrl + wheel
// to zoom around the pointer; F fits, 0 resets. Subtrees collapse. One
// statement at a time (tabs above when the batch has several).
//
// Above it, what to look at first (planInsights.ts: the operator that takes
// most, the worst misestimate, the driver's warnings, a big full read) and
// the misestimates one by one; next to the diagram, the plan as a flame
// graph ("Tiempo") and as a table of operators, per table or per kind
// ("Operadores"). It exports as PNG, SVG or a self-contained HTML page,
// with the values taken out if asked. `context`: the connection the plan
// came from, for "Actualizar estadísticas…" (absent: not offered).

const props = defineProps<{ plans: Plan[]; context?: { connectionId: string; database: string } | null }>();
const { t } = useTranslation();
const conns = useConnectionsStore();

const PAD = 40;

const active = ref(0);
const collapsed = reactive<Record<number, Set<string>>>({});
const plan = computed(() => props.plans[active.value] ?? props.plans[0]);
const basis = computed(() => (plan.value ? basisOf(plan.value) : null));

const layout = computed(() => {
  const p = plan.value;
  if (!p) return { nodes: [] as Laid[], width: 0, height: 0 };
  return layoutTree(p, collapsed[active.value] ?? new Set<string>());
});

function toggle(key: string) {
  const set = collapsed[active.value] ?? (collapsed[active.value] = new Set());
  if (set.has(key)) set.delete(key);
  else set.add(key);
}
function expandAll() { collapsed[active.value] = new Set(); }
function collapseBelow(depth: number) {
  const set = new Set<string>();
  const walk = (n: PlanNode, key: string, d: number) => {
    if (d >= depth && n.children.length) { set.add(key); return; }
    n.children.forEach((c, i) => walk(c, `${key}.${i}`, d + 1));
  };
  if (plan.value) walk(plan.value.root, '0', 0);
  collapsed[active.value] = set;
}

// -- look ---------------------------------------------------------------------------------
const maxRows = computed(() => Math.max(1, ...layout.value.nodes.map((n) => rowsThrough(n.node))));
const stroke = (n: PlanNode) => edgeWidth(rowsThrough(n), maxRows.value);
const fmt = (v: number | null | undefined, digits = 0) =>
  v === null || v === undefined ? '—' : v.toLocaleString(locale(), { maximumFractionDigits: digits });
function compact(v: number | null | undefined) {
  if (v === null || v === undefined) return '—';
  return Intl.NumberFormat(locale(), { notation: 'compact', maximumFractionDigits: 1 }).format(v);
}
function rowsLine(n: PlanNode) {
  const est = estimatedTotal(n);
  if (n.actual_rows !== null) return { text: `${compact(n.actual_rows)} / ${compact(est)}`, off: misestimateOf(n, '') !== null };
  return { text: est !== null ? t('plan:node.estimatedShort', { rows: compact(est) }) : '', off: false };
}
/** The card's bar: its own share of the time, else of the cost. */
function shareTitle(n: Laid) {
  if (n.pct === null) return t('plan:node.noCost');
  if (basis.value?.kind === 'time') return t('plan:node.selfTime', { ms: fmt(selfMs(n.node), 1), pct: fmt(n.pct, 1) });
  return t('plan:node.operatorCost', { pct: fmt(n.pct, 1) });
}
/** "Seq Scan · public.orders", for the findings. */
const opLabel = (n: PlanNode) => (n.object ? `${tb(n.op)} · ${n.object}` : tb(n.op));

// -- viewport: pan & zoom -----------------------------------------------------------------
const vp = ref<HTMLDivElement | null>(null);
const view = reactive({ x: PAD, y: PAD, k: 1 });
const size = reactive({ w: 800, h: 400 });
const MIN_K = 0.15;
const MAX_K = 2.5;

/** Until the user pans or zooms, the plan re-fits when the canvas resizes. */
let userMoved = false;

function zoomAt(k: number, cx: number, cy: number) {
  userMoved = true;
  const nk = Math.min(MAX_K, Math.max(MIN_K, k));
  view.x = cx - (cx - view.x) * (nk / view.k);
  view.y = cy - (cy - view.y) * (nk / view.k);
  view.k = nk;
}
function zoomBy(f: number) { zoomAt(view.k * f, size.w / 2, size.h / 2); }
function fit() {
  userMoved = false;
  const { width, height } = layout.value;
  if (!width) return;
  const k = Math.min(1.1, (size.w - PAD * 2) / width, (size.h - PAD * 2) / height);
  view.k = Math.max(MIN_K, k);
  view.x = (size.w - width * view.k) / 2;
  view.y = Math.max(PAD / 2, (size.h - height * view.k) / 2);
}
function actualSize() {
  zoomAt(1, size.w / 2, size.h / 2);
}
function panBy(dx: number, dy: number) {
  userMoved = true;
  view.x += dx;
  view.y += dy;
}

function onWheel(e: WheelEvent) {
  e.preventDefault();
  if (e.ctrlKey || e.metaKey) {
    // Pinch on a trackpad arrives as ctrl + wheel.
    const r = vp.value!.getBoundingClientRect();
    zoomAt(view.k * Math.exp(-e.deltaY * 0.0025), e.clientX - r.left, e.clientY - r.top);
  } else {
    panBy(-e.deltaX, -e.deltaY);
  }
}

const panning = ref(false);
function onPointerDown(e: PointerEvent) {
  if (e.button !== 0 || (e.target as HTMLElement).closest('.pv-node, .pv-chip, .pv-mini')) return;
  panning.value = true;
  userMoved = true;
  const start = { x: e.clientX, y: e.clientY, vx: view.x, vy: view.y };
  const move = (ev: PointerEvent) => {
    view.x = start.vx + ev.clientX - start.x;
    view.y = start.vy + ev.clientY - start.y;
  };
  const up = () => {
    panning.value = false;
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
  };
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
}

function onKey(e: KeyboardEvent) {
  if (e.metaKey || e.ctrlKey || e.altKey) return;
  const k = e.key.toLowerCase();
  if (k === 'f') { e.preventDefault(); fit(); }
  else if (k === '0') { e.preventDefault(); actualSize(); }
  else if (k === '+' || k === '=') { e.preventDefault(); zoomBy(1.2); }
  else if (k === '-') { e.preventDefault(); zoomBy(1 / 1.2); }
  else if (k === 'escape' && selected.value) { e.preventDefault(); selected.value = null; }
}

let ro: ResizeObserver | null = null;
onMounted(() => {
  ro = new ResizeObserver(() => {
    const r = vp.value?.getBoundingClientRect();
    if (r && r.width) { size.w = r.width; size.h = r.height; }
    if (!userMoved) fit();
  });
  if (vp.value) ro.observe(vp.value);
  nextTick(fit);
});
onBeforeUnmount(() => ro?.disconnect());
// The diagram leaves the page with the original plan's view: observe the new
// one when it comes back.
watch(vp, (el, old) => {
  if (old) ro?.unobserve(old);
  if (el) { ro?.observe(el); void nextTick(() => { if (!userMoved) fit(); }); }
});
watch(() => [props.plans, active.value], () => { selected.value = null; offAt.value = 0; nextTick(fit); });

// -- minimap ---------------------------------------------------------------------------------
const MINI_W = 184;
const MINI_H = 116;
const showMini = ref(true);
const mini = computed(() => {
  const { width, height } = layout.value;
  const s = Math.min((MINI_W - 12) / Math.max(width, 1), (MINI_H - 12) / Math.max(height, 1));
  return { s, ox: (MINI_W - width * s) / 2, oy: (MINI_H - height * s) / 2 };
});
const miniView = computed(() => {
  const m = mini.value;
  const x = m.ox + (-view.x / view.k) * m.s;
  const y = m.oy + (-view.y / view.k) * m.s;
  // Clipped to the minimap, so it reads as a frame even when zoomed out.
  const x1 = Math.max(1, x);
  const y1 = Math.max(1, y);
  const x2 = Math.min(MINI_W - 1, x + (size.w / view.k) * m.s);
  const y2 = Math.min(MINI_H - 1, y + (size.h / view.k) * m.s);
  return { x: x1, y: y1, w: Math.max(0, x2 - x1), h: Math.max(0, y2 - y1) };
});
function miniPoint(e: PointerEvent) {
  userMoved = true;
  const r = (e.currentTarget as HTMLElement).getBoundingClientRect();
  const m = mini.value;
  const wx = (e.clientX - r.left - m.ox) / m.s;
  const wy = (e.clientY - r.top - m.oy) / m.s;
  view.x = size.w / 2 - wx * view.k;
  view.y = size.h / 2 - wy * view.k;
}
function onMiniDown(e: PointerEvent) {
  miniPoint(e);
  const el = e.currentTarget as HTMLElement;
  const move = (ev: PointerEvent) => miniPoint({ ...ev, currentTarget: el } as unknown as PointerEvent);
  const up = () => { window.removeEventListener('pointermove', move); window.removeEventListener('pointerup', up); };
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
}

// -- views ---------------------------------------------------------------------------------
/** Diagram, flame graph, operators table or the engine's own plan. */
const mode = ref<'graph' | 'time' | 'ops' | 'raw'>('graph');

// -- selection / properties ------------------------------------------------------------------
/** The selected operator's key, in every view. */
const selected = ref<string | null>(null);
const sel = computed(() => {
  const p = plan.value;
  const node = p && selected.value ? nodeAt(p.root, selected.value) : null;
  return node ? { node, key: selected.value!, pct: selfShare(node, basis.value) } : null;
});
const selOff = computed(() => (sel.value ? misestimateOf(sel.value.node, sel.value.key) : null));
function select(key: string) {
  selected.value = key;
  if (mode.value === 'graph') vp.value?.focus();
}

/** Show `key` in the diagram: its collapsed ancestors open, selected and
 *  centered. */
async function goTo(key: string) {
  const shut = collapsed[active.value];
  if (shut) for (const a of ancestors(key)) shut.delete(a);
  mode.value = 'graph';
  selected.value = key;
  // The misestimates' counter follows, when it's one of them.
  const i = off.value.findIndex((m) => m.key === key);
  if (i >= 0) offAt.value = i;
  await nextTick();
  const n = layout.value.nodes.find((x) => x.key === key);
  if (!n) return;
  userMoved = true;
  view.x = size.w / 2 - (n.x + W / 2) * view.k;
  view.y = size.h / 2 - (n.y + H / 2) * view.k;
  vp.value?.focus();
}

const ops = computed(() => (plan.value ? flatten(plan.value.root) : []));
const summary = computed(() => {
  const p = plan.value;
  if (!p) return null;
  return {
    operators: ops.value.length,
    warnings: ops.value.reduce((a, o) => a + nodeWarnings(o.node).length, 0),
    cost: p.root.total_cost,
    ms: inclusiveMs(p.root),
    rows: p.root.actual_rows ?? p.root.est_rows,
  };
});
function firstWarning() {
  const o = ops.value.find((x) => nodeWarnings(x.node).length);
  if (o) void goTo(o.key);
}

// -- "Mirá esto primero" and the misestimates ----------------------------------------------------
const found = computed(() => (plan.value ? findings(plan.value) : []));
const findOpen = ref(true);
const off = computed(() => misestimates(ops.value));
const offAt = ref(0);
function stepOff(d: number) {
  if (!off.value.length) return;
  offAt.value = (offAt.value + d + off.value.length) % off.value.length;
  void goTo(off.value[offAt.value].key);
}
function findingIcon(f: Finding) {
  return { hotspot: 'ei-timer', misestimate: 'ei-data-analysis', warning: 'ei-warning-filled', bigScan: 'ei-search' }[f.kind];
}
/** A finding in words, about plan `p` (the one shown, or its masked copy). */
function findingText(p: Plan, f: Finding): string {
  const node = nodeAt(p.root, f.key);
  const op = node ? opLabel(node) : '';
  switch (f.kind) {
    case 'hotspot':
      return f.basis === 'time'
        ? t('plan:findings.hotspotTime', { op, pct: fmt(f.share, 0), ms: fmt(f.value, 1) })
        : t('plan:findings.hotspotCost', { op, pct: fmt(f.share, 0) });
    case 'misestimate': {
      const line = t(f.under ? 'plan:findings.misestimateUnder' : 'plan:findings.misestimateOver', {
        op, est: compact(f.est), actual: compact(f.actual), ratio: fmt(f.ratio, 0),
      });
      return f.others ? `${line} ${t('plan:findings.moreMisestimates', { count: f.others })}` : line;
    }
    case 'warning':
      return f.count > 1 ? t('plan:findings.warningMany', { text: tb(f.text), count: f.count }) : t('plan:findings.warningOne', { op, text: tb(f.text) });
    case 'bigScan':
      return t('plan:findings.bigScan', { op, rows: compact(f.rows) });
  }
}

// -- "Actualizar estadísticas…" ------------------------------------------------------------------
const canRefresh = computed(() => !!props.context && !!conns.driverOf(props.context.connectionId)?.supports_refresh_statistics);
const refreshing = ref(false);
/** The engine's script for the tables behind these operators, in a new
 *  query tab. DBine never runs it. */
async function refreshStats(keys: string[]) {
  const c = props.context;
  const p = plan.value;
  if (!c || !p) return;
  const objects = [...new Set(keys.map((k) => nodeAt(p.root, k)?.object).filter((o): o is string => !!o))];
  if (!objects.length) { ElMessage.info(t('plan:stats.noTables')); return; }
  refreshing.value = true;
  try {
    const s = await api.refreshStatisticsScript(c.connectionId, objects);
    if (!s.statements.length) { ElMessage.info(t('plan:stats.noTables')); return; }
    const sep = conns.driverOf(c.connectionId)?.script_separator ?? '';
    await newQuery(c.connectionId, c.database, s.statements.join(sep ? `\n${sep}\n` : '\n\n'), t('plan:stats.queryName'));
    if (s.warnings.length) ElMessage.warning({ message: s.warnings.map(tb).join('\n'), duration: 8000, showClose: true });
  } catch (e) {
    ElMessage.error(String(e));
  } finally {
    refreshing.value = false;
  }
}

// -- "Tiempo": the flame graph ----------------------------------------------------------------
const flameData = computed(() => (plan.value ? flame(plan.value) : null));
const FLAME_ROW = 24;
function flameTitle(key: string, value: number, own: number, share: number) {
  const n = plan.value ? nodeAt(plan.value.root, key) : null;
  if (!n) return '';
  const unit = flameData.value?.basis.kind === 'time' ? ' ms' : '';
  return `${opLabel(n)}\n${t('plan:flame.withBelow', { value: fmt(value, 2) + unit })}\n${t('plan:flame.own', { value: fmt(own, 2) + unit, pct: fmt(share, 1) })}`;
}
/** The colour of a block: the heavier its own part, the stronger. */
function flameStyle(b: { x: number; w: number; depth: number; share: number }) {
  return {
    left: `${b.x * 100}%`,
    width: `max(1px, calc(${b.w * 100}% - 1px))`,
    top: `${b.depth * FLAME_ROW}px`,
    '--pv-heat': `${Math.round(Math.min(85, 10 + b.share * 1.5))}%`,
  };
}

// -- "Operadores": the table --------------------------------------------------------------------
const groupBy = ref<GroupBy>('operator');
type SortKey = 'share' | 'selfMs' | 'selfCost' | 'actualRows' | 'estRows' | 'executions' | 'ratio' | 'count';
const sortBy = ref<SortKey>('share');
const sortDesc = ref(true);
function sortOn(k: SortKey) {
  if (sortBy.value === k) sortDesc.value = !sortDesc.value;
  else { sortBy.value = k; sortDesc.value = true; }
}
const opRows = computed(() => {
  if (!plan.value) return [] as OpRow[];
  const rows = operatorRows(plan.value, groupBy.value);
  const k = sortBy.value;
  const v = (r: OpRow) => r[k] ?? -1;
  return [...rows].sort((a, b) => (sortDesc.value ? v(b) - v(a) : v(a) - v(b)));
});
const hasTime = computed(() => ops.value.some((o) => o.node.actual_ms !== null || o.node.self_ms));
const hasCost = computed(() => ops.value.some((o) => o.node.total_cost !== null || o.node.self_cost !== null));
const hasActual = computed(() => ops.value.some((o) => o.node.actual_rows !== null));

const batchCost = computed(() => props.plans.reduce((a, p) => a + (p.root.total_cost ?? 0), 0));
const stmtOpen = ref(false);

// Full screen: the plan over the whole window (moved to <body>, so no pane
// clips it), fitted again; Esc leaves it (after closing the properties, when
// a node is selected).
const full = ref(false);
function toggleFull() {
  full.value = !full.value;
  void nextTick(() => {
    fit();
    vp.value?.focus();
  });
}
function onWindowKey(e: KeyboardEvent) {
  if (!full.value || e.key !== 'Escape' || e.defaultPrevented) return;
  if (selected.value) return;
  e.preventDefault();
  toggleFull();
}
onMounted(() => window.addEventListener('keydown', onWindowKey));
onBeforeUnmount(() => window.removeEventListener('keydown', onWindowKey));

// -- raw -----------------------------------------------------------------------------------------
const raw = computed(() => plan.value?.raw ?? '');
const rawLang = computed(() => (plan.value?.raw_format === 'json' ? 'json' : undefined));
async function copyRaw() {
  await navigator.clipboard.writeText(raw.value);
  ElMessage.success({ message: t('common:copied'), duration: 1200 });
}
async function saveRaw() {
  const p = plan.value;
  if (!p) return;
  const ext = p.raw_format === 'showplan_xml' ? 'sqlplan' : p.raw_format === 'json' ? 'json' : 'txt';
  await saveTextFile(p.raw, `plan.${ext}`, [{ name: ext === 'sqlplan' ? t('plan:raw.sqlServerPlan') : ext.toUpperCase(), extensions: [ext] }]);
}

// -- export -------------------------------------------------------------------------------------
/** "Ocultar valores": the export without the statement's literals and the
 *  values in conditions. */
const maskValues = ref(false);
const exportFormat: ExportFormat = { tb, num: fmt, short: compact };

/** The SVG's size, from its own attributes. */
function svgSize(svg: string) {
  const m = /width="([\d.]+)" height="([\d.]+)"/.exec(svg);
  return { w: Number(m?.[1] ?? 800), h: Number(m?.[2] ?? 600) };
}
/** The SVG drawn on a canvas at twice its size (less for huge plans, which
 *  a canvas can't hold), as base64 PNG. */
async function svgToPng(svg: string): Promise<string> {
  const { w, h } = svgSize(svg);
  const scale = Math.min(2, Math.sqrt(100_000_000 / (w * h)), 16_000 / w, 16_000 / h);
  const img = new Image();
  await new Promise<void>((ok, ko) => {
    img.onload = () => ok();
    img.onerror = () => ko(new Error(t('plan:export.imageFailed')));
    img.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
  });
  const canvas = document.createElement('canvas');
  canvas.width = Math.max(1, Math.round(w * scale));
  canvas.height = Math.max(1, Math.round(h * scale));
  const g = canvas.getContext('2d')!;
  g.scale(scale, scale);
  g.drawImage(img, 0, 0, w, h);
  return canvas.toDataURL('image/png').split(',', 2)[1];
}
function reportText(p: Plan): ReportText {
  const ms = inclusiveMs(p.root);
  const parts = [t('plan:export.operators', { count: flatten(p.root).length })];
  if (ms !== null) parts.push(`${fmt(ms, 1)} ms`);
  else if (p.root.total_cost !== null) parts.push(`${t('plan:summary.cost')} ${fmt(p.root.total_cost, 4)}`);
  return {
    title: t('plan:export.title'),
    kind: p.actual ? t('plan:actualPlan') : t('plan:estimatedPlan'),
    summary: parts.join(' · '),
    statement: t('plan:export.statement'),
    findings: t('plan:findings.title'),
    findingLines: findings(p).map((f) => findingText(p, f)),
    diagram: t('plan:diagram'),
    operators: t('plan:operators'),
    properties: t('plan:props.properties'),
    raw: t('plan:rawPlan'),
    columns: [t('plan:ops.operator'), t('plan:props.object'), t('plan:ops.selfTime'), t('plan:ops.share'), t('plan:ops.actualRows'), t('plan:ops.estRows'), t('plan:props.executions')],
    fields: {
      estimated: t('plan:props.estimatedPerExecution'), actual: t('plan:props.actualTotal'), executions: t('plan:props.executions'),
      time: t('plan:props.actualTime'), selfTime: t('plan:props.selfTime'), cost: t('plan:props.subtree'), warnings: t('plan:export.warning'),
    },
    footer: t('plan:export.footer', { date: new Date().toLocaleString(locale()) }),
  };
}
async function exportAs(kind: 'png' | 'svg' | 'html') {
  const shown = plan.value;
  if (!shown) return;
  const p = maskValues.value ? maskPlan(shown) : shown;
  const svg = diagramSvg(layoutTree(p, collapsed[active.value] ?? new Set()), exportFormat, t('plan:node.estimatedShort', { rows: '{{rows}}' }));
  const name = 'plan';
  try {
    if (kind === 'svg') await saveTextFile(svg, `${name}.svg`, [{ name: 'SVG', extensions: ['svg'] }]);
    else if (kind === 'png') await saveBinaryFile(await svgToPng(svg), `${name}.png`, [{ name: 'PNG', extensions: ['png'] }]);
    else await saveTextFile(planHtml(p, svg, reportText(p), exportFormat, locale()), `${name}.html`, [{ name: 'HTML', extensions: ['html'] }]);
  } catch (e) {
    ElMessage.error(String(e));
  }
}
function onExport(cmd: 'png' | 'svg' | 'html') { void exportAs(cmd); }
</script>

<template>
  <Teleport to="body" :disabled="!full">
  <div class="pv" :class="{ full }">
    <!-- statement tabs + summary -->
    <div class="pv-top">
      <div v-if="plans.length > 1" class="pv-stmts">
        <button
          v-for="(p, i) in plans"
          :key="i"
          class="pv-stmt-tab"
          :class="{ on: i === active }"
          :title="p.statement"
          @click="active = i"
        >
          {{ $t('plan:query', { n: i + 1 }) }}
          <span v-if="batchCost > 0 && p.root.total_cost !== null" class="pv-stmt-pct">{{ fmt((p.root.total_cost / batchCost) * 100, 0) }}%</span>
        </button>
      </div>
      <div v-if="summary && plan" class="pv-summary">
        <span class="pv-badge" :class="{ actual: plan.actual }">{{ plan.actual ? $t('plan:actualPlan') : $t('plan:estimatedPlan') }}</span>
        <span class="pv-metric"><em>{{ $t('plan:summary.operators') }}</em>{{ summary.operators }}</span>
        <span v-if="summary.cost !== null" class="pv-metric"><em>{{ $t('plan:summary.cost') }}</em>{{ fmt(summary.cost, 4) }}</span>
        <span v-if="summary.ms !== null" class="pv-metric"><em>{{ $t('plan:summary.time') }}</em>{{ fmt(summary.ms, 1) }} ms</span>
        <span v-if="summary.rows !== null" class="pv-metric"><em>{{ $t('plan:summary.rows') }}</em>{{ fmt(summary.rows) }}</span>
        <button v-if="summary.warnings" class="pv-metric pv-warnbtn" :title="$t('plan:summary.firstWarning')" @click="firstWarning">
          <el-icon><ei-warning-filled /></el-icon>{{ $t('plan:summary.warnings', { count: summary.warnings }) }}
        </button>
        <span v-if="off.length" class="pv-metric pv-offnav" :title="$t('plan:misestimates.tip')">
          <em>{{ $t('plan:misestimates.label') }}</em>
          <button :aria-label="$t('plan:misestimates.previous')" :title="$t('plan:misestimates.previous')" @click="stepOff(-1)"><el-icon><ei-arrow-left /></el-icon></button>
          <span class="pv-offpos">{{ offAt + 1 }}/{{ off.length }}</span>
          <button :aria-label="$t('plan:misestimates.next')" :title="$t('plan:misestimates.next')" @click="stepOff(1)"><el-icon><ei-arrow-right /></el-icon></button>
        </span>
        <div class="nm-spacer" />
        <div class="pv-seg" role="group">
          <button :class="{ on: mode === 'graph' }" @click="mode = 'graph'">{{ $t('plan:diagram') }}</button>
          <button
            :class="{ on: mode === 'time' }" :disabled="!flameData"
            :title="flameData ? $t('plan:flame.tip') : $t('plan:flame.unavailable')" @click="mode = 'time'"
          >{{ $t('plan:time') }}</button>
          <button :class="{ on: mode === 'ops' }" :title="$t('plan:ops.tip')" @click="mode = 'ops'">{{ $t('plan:operators') }}</button>
          <button :class="{ on: mode === 'raw' }" @click="mode = 'raw'">{{ $t('plan:rawPlan') }}</button>
        </div>
        <el-dropdown trigger="click" @command="onExport">
          <button class="pv-metric pv-fullbtn" :title="$t('plan:export.tip')">
            <el-icon><ei-download /></el-icon>{{ $t('plan:export.button') }}
          </button>
          <template #dropdown>
            <el-dropdown-menu>
              <el-dropdown-item command="png">{{ $t('plan:export.png') }}</el-dropdown-item>
              <el-dropdown-item command="svg">{{ $t('plan:export.svg') }}</el-dropdown-item>
              <el-dropdown-item command="html">{{ $t('plan:export.html') }}</el-dropdown-item>
              <div class="pv-export-mask" @click.stop>
                <el-checkbox v-model="maskValues" size="small">{{ $t('plan:export.mask') }}</el-checkbox>
                <div class="pv-export-hint">{{ $t('plan:export.maskHint') }}</div>
              </div>
            </el-dropdown-menu>
          </template>
        </el-dropdown>
        <button
          class="pv-metric pv-fullbtn" :aria-pressed="full"
          :title="full ? $t('plan:exitFullScreenTip') : $t('plan:fullScreenTip')" @click="toggleFull"
        >
          <el-icon><component :is="full ? 'ei-bottom-left' : 'ei-top-right'" /></el-icon>{{ full ? $t('plan:exitFullScreen') : $t('plan:fullScreen') }}
        </button>
      </div>
      <div v-if="plan?.statement" v-key-activate :aria-expanded="stmtOpen" class="pv-sql nm-selectable" :class="{ open: stmtOpen }" :title="$t('plan:statementTitle')" @click="stmtOpen = !stmtOpen">
        {{ plan.statement }}
      </div>
      <!-- what to look at first -->
      <div v-if="plan && found.length && mode !== 'raw'" class="pv-find">
        <button class="pv-find-head" :aria-expanded="findOpen" @click="findOpen = !findOpen">
          <el-icon class="pv-find-chev" :class="{ open: findOpen }"><ei-arrow-right /></el-icon>
          {{ $t('plan:findings.title') }}
          <span class="pv-find-count">{{ found.length }}</span>
        </button>
        <ol v-if="findOpen" class="pv-find-list">
          <li v-for="(f, i) in found" :key="i" :class="`k-${f.kind}`">
            <el-icon class="pv-find-ic"><component :is="findingIcon(f)" /></el-icon>
            <span class="pv-find-text nm-selectable">{{ findingText(plan, f) }}</span>
            <button class="pv-link" @click="goTo(f.key)">{{ $t('plan:findings.go') }}</button>
            <button
              v-if="f.kind === 'misestimate' && canRefresh" class="pv-link" :disabled="refreshing"
              :title="$t('plan:stats.tip')" @click="refreshStats(off.map((m) => m.key))"
            >{{ $t('plan:stats.button') }}</button>
          </li>
        </ol>
      </div>
    </div>

    <div v-if="mode !== 'raw'" class="pv-body">
      <!-- diagram -->
      <div
        v-show="mode === 'graph'"
        ref="vp"
        class="pv-viewport"
        :class="{ panning }"
        tabindex="0"
        @wheel="onWheel"
        @pointerdown="onPointerDown"
        @keydown="onKey"
      >
        <div class="pv-world" :style="{ transform: `translate(${view.x}px, ${view.y}px) scale(${view.k})` }">
          <svg class="pv-edges" :width="layout.width + 40" :height="layout.height + 40">
            <defs>
              <marker id="pv-arrow" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="3.2" markerHeight="3.2" orient="auto-start-reverse">
                <path d="M 10 0 L 0 5 L 10 10 z" style="fill: var(--pv-arrow)" />
              </marker>
              <marker id="pv-arrow-hot" viewBox="0 0 10 10" refX="1" refY="5" markerWidth="3.2" markerHeight="3.2" orient="auto-start-reverse">
                <path d="M 10 0 L 0 5 L 10 10 z" style="fill: var(--pv-hot)" />
              </marker>
            </defs>
            <g v-for="n in layout.nodes.filter((x) => x.parent)" :key="n.key">
              <path
                :d="edgePath(n)"
                fill="none"
                :class="['pv-edge', { hot: n.hot }]"
                :stroke-width="stroke(n.node)"
                :marker-end="n.hot ? 'url(#pv-arrow-hot)' : 'url(#pv-arrow)'"
              >
                <title>{{ n.node.actual_rows !== null ? $t('plan:edge.actualRows', { rows: fmt(n.node.actual_rows) }) + '\n' : '' }}{{ n.node.est_rows !== null ? $t('plan:edge.estimatedRows', { rows: fmt(n.node.est_rows, 1) }) : '' }}</title>
              </path>
              <text
                v-if="view.k >= 0.55 && rowsThrough(n.node) > 0"
                class="pv-edge-label"
                :x="n.x - 10"
                :y="n.y + H / 2 - 8"
                text-anchor="end"
              >{{ compact(rowsThrough(n.node)) }}</text>
            </g>
          </svg>

          <div
            v-for="n in layout.nodes"
            :key="n.key"
            v-key-activate
            class="pv-node"
            :class="[`sev-${severity(n.pct)}`, `tone-${category(n.node.op).tone}`, { sel: selected === n.key, hot: n.hot, root: !n.parent }]"
            :style="{ left: n.x + 'px', top: n.y + 'px', width: W + 'px', height: H + 'px' }"
            @click.stop="select(n.key)"
          >
            <div class="pv-node-head">
              <span class="pv-ic"><el-icon><component :is="`ei-${category(n.node.op).icon}`" /></el-icon></span>
              <div class="pv-names">
                <div class="pv-op" :title="tb(n.node.op)">{{ tb(n.node.op) }}</div>
                <div v-if="n.node.detail" class="pv-detail" :title="tb(n.node.detail)">{{ tb(n.node.detail) }}</div>
              </div>
              <el-icon v-if="nodeWarnings(n.node).length" class="pv-warn" :title="nodeWarnings(n.node).map(tb).join('\n')"><ei-warning-filled /></el-icon>
            </div>
            <div class="pv-obj" :title="n.node.object ?? ''">{{ n.node.object ?? '' }}</div>
            <div class="pv-foot">
              <div class="pv-costbar" :title="shareTitle(n)">
                <span :style="{ width: Math.min(100, n.pct ?? 0) + '%' }" />
              </div>
              <span class="pv-pct">{{ n.pct !== null ? fmt(n.pct, 0) + '%' : '' }}</span>
            </div>
            <div class="pv-stats">
              <span :class="{ off: rowsLine(n.node).off }" :title="n.node.actual_rows !== null ? $t('plan:node.actualEstimatedRows') : $t('plan:node.estimatedRows')">{{ rowsLine(n.node).text }}</span>
              <span v-if="selfMs(n.node) !== null" :title="$t('plan:node.selfTimeShort', { ms: fmt(n.node.actual_ms, 1) })">{{ fmt(selfMs(n.node), 1) }} ms</span>
            </div>
            <button
              v-if="n.node.children.length"
              class="pv-chip"
              :title="n.hidden ? $t('plan:node.expand', { count: n.hidden }) : $t('plan:node.collapse')"
              @click.stop="toggle(n.key)"
            >{{ n.hidden ? `+${n.hidden}` : '−' }}</button>
          </div>
        </div>

        <!-- zoom controls -->
        <div class="pv-zoom" @pointerdown.stop>
          <button :aria-label="$t('plan:zoom.zoomOut')" :title="$t('plan:zoom.zoomOut')" @click="zoomBy(1 / 1.2)"><el-icon><ei-minus /></el-icon></button>
          <button class="pv-zoom-pct" :title="$t('plan:zoom.actualSize')" @click="actualSize">{{ Math.round(view.k * 100) }}%</button>
          <button :aria-label="$t('plan:zoom.zoomIn')" :title="$t('plan:zoom.zoomIn')" @click="zoomBy(1.2)"><el-icon><ei-plus /></el-icon></button>
          <span class="pv-zoom-sep" />
          <button :aria-label="$t('plan:zoom.fit')" :title="$t('plan:zoom.fit')" @click="fit"><el-icon><ei-full-screen /></el-icon></button>
          <button :aria-label="$t('plan:zoom.expandAll')" :title="$t('plan:zoom.expandAll')" @click="expandAll"><el-icon><ei-expand /></el-icon></button>
          <button :aria-label="$t('plan:zoom.collapseBelow')" :title="$t('plan:zoom.collapseBelow')" @click="collapseBelow(3)"><el-icon><ei-fold /></el-icon></button>
          <button :aria-label="$t('plan:zoom.minimap')" :class="{ on: showMini }" :title="$t('plan:zoom.minimap')" @click="showMini = !showMini"><el-icon><ei-map-location /></el-icon></button>
        </div>

        <!-- minimap -->
        <div v-if="showMini && layout.nodes.length > 3" class="pv-mini" :style="{ width: MINI_W + 'px', height: MINI_H + 'px' }" @pointerdown.stop="onMiniDown">
          <svg :width="MINI_W" :height="MINI_H">
            <rect
              v-for="n in layout.nodes"
              :key="n.key"
              :x="mini.ox + n.x * mini.s"
              :y="mini.oy + n.y * mini.s"
              :width="Math.max(2, W * mini.s)"
              :height="Math.max(2, H * mini.s)"
              :class="['pv-mini-node', `sev-${severity(n.pct)}`]"
              rx="1"
            />
            <rect class="pv-mini-view" :x="miniView.x" :y="miniView.y" :width="miniView.w" :height="miniView.h" rx="2" />
          </svg>
        </div>

        <div class="pv-hint">{{ $t('plan:hint') }}</div>
      </div>

      <!-- flame graph -->
      <div v-if="mode === 'time' && flameData" class="pv-flame">
        <div class="pv-flame-legend">
          {{ flameData.basis.kind === 'time' ? $t('plan:flame.byTime') : $t('plan:flame.byCost') }}
        </div>
        <div class="pv-flame-area" :style="{ height: flameData.depth * FLAME_ROW + 'px' }">
          <div
            v-for="b in flameData.blocks"
            :key="b.key"
            v-key-activate
            class="pv-flame-block"
            :class="[`tone-${category(nodeAt(plan!.root, b.key)?.op ?? '').tone}`, { sel: selected === b.key }]"
            :style="flameStyle(b)"
            :title="flameTitle(b.key, b.value, b.self, b.share)"
            @click="select(b.key)"
            @dblclick="goTo(b.key)"
          >
            <span>{{ nodeAt(plan!.root, b.key) ? opLabel(nodeAt(plan!.root, b.key)!) : '' }}</span>
          </div>
        </div>
        <div class="pv-flame-hint">{{ $t('plan:flame.hint') }}</div>
      </div>

      <!-- operators -->
      <div v-if="mode === 'ops'" class="pv-ops">
        <div class="pv-ops-bar">
          <div class="pv-seg" role="group">
            <button :class="{ on: groupBy === 'operator' }" @click="groupBy = 'operator'">{{ $t('plan:ops.byOperator') }}</button>
            <button :class="{ on: groupBy === 'object' }" @click="groupBy = 'object'">{{ $t('plan:ops.byObject') }}</button>
            <button :class="{ on: groupBy === 'kind' }" @click="groupBy = 'kind'">{{ $t('plan:ops.byKind') }}</button>
          </div>
          <span class="nm-muted">{{ $t('plan:ops.hint') }}</span>
        </div>
        <div class="pv-ops-scroll">
          <table class="pv-ops-table">
            <thead>
              <tr>
                <th>{{ groupBy === 'object' ? $t('plan:props.object') : $t('plan:ops.operator') }}</th>
                <th v-if="groupBy !== 'operator'" class="n sortable" @click="sortOn('count')">{{ $t('plan:ops.count') }}</th>
                <th v-if="hasTime" class="n sortable" @click="sortOn('selfMs')">{{ $t('plan:ops.selfTime') }}</th>
                <th v-if="basis" class="n sortable" :class="{ on: sortBy === 'share' }" @click="sortOn('share')">{{ $t('plan:ops.share') }}</th>
                <th v-if="hasCost" class="n sortable" @click="sortOn('selfCost')">{{ $t('plan:ops.selfCost') }}</th>
                <th v-if="hasActual" class="n sortable" @click="sortOn('actualRows')">{{ $t('plan:ops.actualRows') }}</th>
                <th class="n sortable" @click="sortOn('estRows')">{{ $t('plan:ops.estRows') }}</th>
                <th class="n sortable" @click="sortOn('executions')">{{ $t('plan:props.executions') }}</th>
                <th v-if="hasActual" class="n sortable" @click="sortOn('ratio')">{{ $t('plan:ops.misestimate') }}</th>
              </tr>
            </thead>
            <tbody>
              <tr
                v-for="r in opRows"
                :key="r.keys[0] + r.label"
                :class="{ sel: r.keys.includes(selected ?? '') }"
                @click="select(r.keys[0])"
                @dblclick="goTo(r.keys[0])"
              >
                <td class="pv-ops-name">
                  <span>{{ groupBy === 'object' ? r.label : tb(r.label) }}</span>
                  <span v-if="groupBy === 'operator' && r.object" class="pv-ops-obj">{{ r.object }}</span>
                </td>
                <td v-if="groupBy !== 'operator'" class="n">{{ r.count }}</td>
                <td v-if="hasTime" class="n">{{ r.selfMs !== null ? fmt(r.selfMs, 1) + ' ms' : '—' }}</td>
                <td v-if="basis" class="n">
                  <span class="pv-ops-share"><span :class="`sev-${severity(r.share)}`" :style="{ width: Math.min(100, r.share ?? 0) + '%' }" /></span>
                  {{ r.share !== null ? fmt(r.share, 1) + ' %' : '—' }}
                </td>
                <td v-if="hasCost" class="n">{{ fmt(r.selfCost, 4) }}</td>
                <td v-if="hasActual" class="n">{{ fmt(r.actualRows) }}</td>
                <td class="n">{{ fmt(r.estRows, 1) }}</td>
                <td class="n">{{ fmt(r.executions) }}</td>
                <td v-if="hasActual" class="n" :class="{ off: r.ratio !== null }">{{ r.ratio !== null ? fmt(r.ratio, 0) + '×' : '' }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </div>

      <!-- properties -->
      <aside v-if="sel" class="pv-props nm-selectable">
        <header class="pv-props-head">
          <span class="pv-ic big" :class="`tone-${category(sel.node.op).tone}`"><el-icon><component :is="`ei-${category(sel.node.op).icon}`" /></el-icon></span>
          <div class="pv-props-title">
            <strong>{{ tb(sel.node.op) }}</strong>
            <span v-if="sel.node.detail">{{ tb(sel.node.detail) }}</span>
          </div>
          <button v-if="mode !== 'graph'" :aria-label="$t('plan:props.showInDiagram')" class="ide-icon-btn" :title="$t('plan:props.showInDiagram')" @click="goTo(sel.key)"><el-icon><ei-aim /></el-icon></button>
          <button :aria-label="$t('plan:props.close')" class="ide-icon-btn" :title="$t('plan:props.close')" @click="selected = null"><el-icon><ei-close /></el-icon></button>
        </header>

        <section v-if="selOff || nodeWarnings(sel.node).length" class="pv-sec">
          <div v-if="selOff" class="pv-callout">
            <el-icon><ei-data-analysis /></el-icon>
            <span>
              {{ $t(selOff.under ? 'plan:misestimates.under' : 'plan:misestimates.over', { est: fmt(selOff.est, 1), actual: fmt(selOff.actual), ratio: fmt(selOff.ratio, 0) }) }}
              <button v-if="canRefresh && sel.node.object" class="pv-link" :disabled="refreshing" :title="$t('plan:stats.tip')" @click="refreshStats([sel.key])">{{ $t('plan:stats.button') }}</button>
            </span>
          </div>
          <div v-for="(w, i) in nodeWarnings(sel.node)" :key="i" class="pv-callout">
            <el-icon><ei-warning-filled /></el-icon><span>{{ tb(w) }}</span>
          </div>
        </section>

        <section v-if="sel.node.total_cost !== null || sel.node.self_cost !== null" class="pv-sec">
          <h4>{{ $t('plan:summary.cost') }}</h4>
          <div class="pv-bigbar" :class="`sev-${severity(basis?.kind === 'cost' ? sel.pct : null)}`"><span :style="{ width: Math.min(100, basis?.kind === 'cost' ? sel.pct ?? 0 : 0) + '%' }" /></div>
          <dl>
            <dt>{{ $t('plan:props.operator') }}</dt><dd>{{ basis?.kind === 'cost' && sel.pct !== null ? fmt(sel.pct, 1) + ' %' : '—' }}</dd>
            <dt>{{ $t('plan:props.self') }}</dt><dd>{{ fmt(selfCost(sel.node), 6) }}</dd>
            <dt>{{ $t('plan:props.subtree') }}</dt><dd>{{ fmt(sel.node.total_cost, 6) }}</dd>
          </dl>
        </section>

        <section class="pv-sec">
          <h4>{{ $t('plan:props.rowsAndTime') }}</h4>
          <div v-if="basis?.kind === 'time'" class="pv-bigbar" :class="`sev-${severity(sel.pct)}`"><span :style="{ width: Math.min(100, sel.pct ?? 0) + '%' }" /></div>
          <dl>
            <dt>{{ $t('plan:props.estimatedPerExecution') }}</dt><dd>{{ fmt(sel.node.est_rows, 2) }}</dd>
            <dt>{{ $t('plan:props.actualTotal') }}</dt><dd :class="{ off: !!selOff }">{{ fmt(sel.node.actual_rows) }}</dd>
            <dt>{{ $t('plan:props.executions') }}</dt><dd>{{ fmt(sel.node.executions) }}</dd>
            <dt>{{ $t('plan:props.actualTime') }}</dt><dd>{{ sel.node.actual_ms !== null ? fmt(sel.node.actual_ms, 3) + ' ms' : '—' }}</dd>
            <dt>{{ $t('plan:props.selfTime') }}</dt>
            <dd>{{ selfMs(sel.node) !== null ? fmt(selfMs(sel.node), 3) + ' ms' : '—' }}<template v-if="basis?.kind === 'time' && sel.pct !== null"> · {{ fmt(sel.pct, 1) }} %</template></dd>
          </dl>
        </section>

        <section v-if="sel.node.object" class="pv-sec">
          <h4>{{ $t('plan:props.object') }}</h4>
          <code class="pv-code">{{ sel.node.object }}</code>
        </section>

        <section v-if="sel.node.props.length" class="pv-sec">
          <h4>{{ $t('plan:props.properties') }}</h4>
          <dl class="pv-props-list">
            <template v-for="([k, v], i) in sel.node.props" :key="i">
              <dt>{{ tb(k) }}</dt><dd>{{ tb(v) }}</dd>
            </template>
          </dl>
        </section>
      </aside>
    </div>

    <div v-else class="pv-raw">
      <div class="pv-raw-bar">
        <el-button size="small" @click="copyRaw"><el-icon><ei-copy-document /></el-icon>&nbsp;{{ $t('common:copy') }}</el-button>
        <el-button size="small" @click="saveRaw"><el-icon><ei-download /></el-icon>&nbsp;{{ $t('plan:raw.save') }}</el-button>
        <span class="nm-muted">{{ plan?.raw_format === 'showplan_xml' ? $t('plan:raw.ssmsHint') : '' }}</span>
      </div>
      <CodeEditor :model-value="raw" :language="rawLang" read-only />
    </div>
  </div>
  </Teleport>
</template>

<style scoped>
.pv {
  --pv-card: var(--nm-card);
  --pv-card-2: var(--nm-card-head);
  --pv-line: var(--nm-card-line);
  --pv-edge: #5d6168;
  --pv-arrow: #6b6f76;
  --pv-hot: #e8a33d;
  --pv-badge-bg: #2d3340;
  --pv-badge-fg: #9fb8e6;
  --pv-badge-act-bg: #1f3a28;
  --pv-badge-act-fg: #9ed6a8;
  --pv-root: #25303f;
  --pv-ic-bg: #2f3238;
  --pv-ic-fg: #b9c0cb;
  --pv-ink: #cfd3da;
  --pv-callout: #e8d6a6;
  --pv-mini-mid: #8a7414;
  --pv-mini-high: #a33838;
  --pv-low: var(--nm-accent);
  --pv-mid: var(--nm-warning);
  --pv-high: var(--nm-danger);
  --pv-flame-base: var(--nm-card);
  display: flex; flex-direction: column; height: 100%; min-height: 0;
}
.pv.full { position: fixed; inset: 0; z-index: 2500; background: var(--nm-bg); }
.pv-fullbtn { display: inline-flex; align-items: center; gap: 4px; margin-left: 8px; border: 1px solid var(--nm-border-soft); border-radius: 4px; background: none; cursor: pointer; color: var(--nm-text); }
.pv-fullbtn:hover { background: var(--ide-hover); }

/* header */
.pv-top { flex-shrink: 0; border-bottom: 1px solid var(--nm-border-soft); background: var(--ide-editor); }
.pv-stmts { display: flex; gap: 2px; padding: 6px 10px 0; overflow-x: auto; }
.pv-stmt-tab {
  display: inline-flex; align-items: center; gap: 6px; padding: 4px 10px; font: inherit; font-size: 12px;
  color: var(--nm-text-dim); background: transparent; border: 1px solid transparent; border-bottom: none;
  border-radius: 4px 4px 0 0; cursor: pointer; white-space: nowrap;
}
.pv-stmt-tab.on { color: var(--nm-text-strong); background: var(--ide-sidebar); border-color: var(--nm-border-soft); }
.pv-stmt-pct { font-size: 10.5px; padding: 0 5px; border-radius: 8px; background: var(--ide-button-2); }
.pv-summary { display: flex; align-items: center; gap: 14px; padding: 6px 12px; flex-wrap: wrap; }
.pv-badge { font-size: 11px; font-weight: 600; letter-spacing: 0.02em; padding: 2px 8px; border-radius: 10px; background: var(--pv-badge-bg); color: var(--pv-badge-fg); }
.pv-badge.actual { background: var(--pv-badge-act-bg); color: var(--pv-badge-act-fg); }
.pv-metric { display: inline-flex; align-items: baseline; gap: 5px; font-size: 12.5px; color: var(--nm-text-strong); font-variant-numeric: tabular-nums; }
.pv-metric em { font-style: normal; font-size: 11px; color: var(--nm-text-dim); }
.pv-warnbtn { gap: 4px; align-items: center; border: none; background: color-mix(in srgb, var(--nm-warning) 12%, transparent); color: var(--nm-git-modified); padding: 2px 8px; border-radius: 10px; cursor: pointer; font: inherit; font-size: 12px; }
.pv-warnbtn:hover { background: color-mix(in srgb, var(--nm-warning) 20%, transparent); }
.pv-seg { display: inline-flex; border: 1px solid var(--nm-border); border-radius: 4px; overflow: hidden; }
.pv-seg button { padding: 3px 10px; font: inherit; font-size: 12px; border: none; background: transparent; color: var(--nm-text-dim); cursor: pointer; }
.pv-seg button.on { background: var(--ide-selection); color: var(--nm-text-strong); }
.pv-seg button:disabled { opacity: 0.45; cursor: default; }
.pv-offnav { gap: 2px; align-items: center; }
.pv-offnav button { display: inline-flex; align-items: center; border: none; background: none; color: var(--nm-text); cursor: pointer; padding: 2px 3px; border-radius: 4px; }
.pv-offnav button:hover { background: var(--ide-hover); }
.pv-offpos { font-size: 12px; min-width: 28px; text-align: center; color: var(--nm-warn-fg); }
.pv-export-mask { padding: 6px 16px 4px; border-top: 1px solid var(--nm-border-soft); margin-top: 4px; max-width: 260px; }
.pv-export-hint { font-size: 11px; color: var(--nm-text-dim); line-height: 1.35; white-space: normal; }
.pv-link { border: none; background: none; padding: 0 4px; font: inherit; font-size: 12px; color: var(--nm-accent-2); cursor: pointer; white-space: nowrap; }
.pv-link:hover { text-decoration: underline; }
.pv-link:disabled { opacity: 0.5; cursor: default; text-decoration: none; }

/* what to look at first */
.pv-find { margin: 0 12px 8px; border: 1px solid var(--nm-border-soft); border-radius: 6px; background: var(--ide-sidebar); }
.pv-find-head { display: flex; align-items: center; gap: 6px; width: 100%; padding: 4px 8px; border: none; background: none; font: inherit; font-size: 12px; font-weight: 600; color: var(--nm-text-strong); cursor: pointer; text-align: left; }
.pv-find-chev { transition: transform 0.12s; }
.pv-find-chev.open { transform: rotate(90deg); }
.pv-find-count { font-size: 10.5px; font-weight: 600; padding: 0 6px; border-radius: 8px; background: var(--ide-button-2); color: var(--nm-text); }
.pv-find-list { margin: 0; padding: 0 8px 6px 10px; list-style: none; display: flex; flex-direction: column; gap: 2px; max-height: 30vh; overflow: auto; }
.pv-find-list li { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--nm-text); min-width: 0; }
.pv-find-ic { flex-shrink: 0; color: var(--nm-text-dim); }
.k-hotspot .pv-find-ic { color: var(--nm-error-fg); }
.k-misestimate .pv-find-ic, .k-warning .pv-find-ic { color: var(--nm-warn-fg); }
.pv-find-text { flex: 0 1 auto; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

/* flame graph */
.pv-flame { flex: 1; min-width: 0; overflow: auto; padding: 10px 12px; background: var(--nm-canvas); display: flex; flex-direction: column; gap: 8px; }
.pv-flame-legend, .pv-flame-hint { font-size: 11px; color: var(--nm-text-dim); }
.pv-flame-area { position: relative; flex-shrink: 0; min-width: 480px; }
.pv-flame-block {
  position: absolute; height: 22px; box-sizing: border-box; padding: 0 6px; border-radius: 3px; overflow: hidden; cursor: pointer;
  display: flex; align-items: center; font-size: 11.5px; color: var(--nm-text-strong);
  background: color-mix(in srgb, var(--pv-high) var(--pv-heat), var(--pv-flame-base));
  border: 1px solid color-mix(in srgb, var(--pv-high) calc(var(--pv-heat) + 10%), var(--pv-flame-base));
}
.pv-flame-block span { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.pv-flame-block:hover { filter: brightness(1.12); }
.pv-flame-block.sel { outline: 2px solid var(--ide-focus); outline-offset: -1px; }

/* operators */
.pv-ops { flex: 1; min-width: 0; display: flex; flex-direction: column; }
.pv-ops-bar { display: flex; align-items: center; gap: 12px; padding: 6px 12px; border-bottom: 1px solid var(--nm-border-soft); font-size: 11.5px; }
.pv-ops-scroll { flex: 1; min-height: 0; overflow: auto; }
.pv-ops-table { width: 100%; border-collapse: collapse; font-size: 12px; }
.pv-ops-table th { position: sticky; top: 0; z-index: 1; background: var(--ide-editor); text-align: left; font-weight: 600; font-size: 11px; color: var(--nm-text-dim); padding: 5px 10px; border-bottom: 1px solid var(--nm-border); white-space: nowrap; }
.pv-ops-table th.sortable { cursor: pointer; }
.pv-ops-table th.sortable:hover { color: var(--nm-text-strong); }
.pv-ops-table td { padding: 4px 10px; border-bottom: 1px solid var(--nm-border-soft); color: var(--nm-text); white-space: nowrap; }
.pv-ops-table .n { text-align: right; font-variant-numeric: tabular-nums; }
.pv-ops-table td.off { color: var(--nm-warn-fg); }
.pv-ops-table tbody tr { cursor: pointer; }
.pv-ops-table tbody tr:hover { background: var(--ide-hover); }
.pv-ops-table tbody tr.sel { background: var(--ide-selection); }
.pv-ops-name { max-width: 380px; overflow: hidden; text-overflow: ellipsis; }
.pv-ops-obj { margin-left: 8px; font-family: var(--nm-mono); font-size: 11px; color: var(--nm-syn-type); }
.pv-ops-share { display: inline-block; vertical-align: middle; width: 48px; height: 4px; margin-right: 6px; border-radius: 2px; background: var(--nm-card-chip); overflow: hidden; }
.pv-ops-share span { display: block; height: 100%; background: var(--pv-low); }
.pv-ops-share span.sev-mid { background: var(--pv-mid); }
.pv-ops-share span.sev-high { background: var(--pv-high); }
.pv-sql {
  margin: 0 12px 8px; padding: 6px 10px; font-family: var(--nm-mono); font-size: 11.5px; line-height: 1.5;
  color: var(--nm-text); background: var(--ide-sidebar); border-radius: 4px; white-space: pre-wrap;
  max-height: 3em; overflow: hidden; cursor: pointer; position: relative;
}
.pv-sql.open { max-height: 40vh; overflow: auto; }

/* canvas */
.pv-body { flex: 1; min-height: 0; display: flex; }
.pv-viewport {
  position: relative; flex: 1; min-width: 0; overflow: hidden; cursor: grab;
  background-color: var(--nm-canvas);
  background-image: radial-gradient(circle, var(--nm-canvas-dot) 1px, transparent 1.2px);
  background-size: 20px 20px;
}
.pv-viewport.panning { cursor: grabbing; }
.pv-world { position: absolute; left: 0; top: 0; transform-origin: 0 0; will-change: transform; }
.pv-edges { position: absolute; left: 0; top: 0; overflow: visible; pointer-events: none; }
.pv-edges path { pointer-events: stroke; }
.pv-edge { stroke: var(--pv-edge); stroke-linecap: round; stroke-linejoin: round; opacity: 0.85; }
.pv-edge.hot { stroke: var(--pv-hot); opacity: 1; }
.pv-edge-label { font-size: 10.5px; fill: var(--nm-card-dim); font-family: var(--nm-mono); }

/* operator card */
.pv-node {
  position: absolute; display: flex; flex-direction: column; gap: 4px; padding: 9px 11px 8px;
  background: var(--pv-card); border: 1px solid var(--pv-line); border-radius: 8px;
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.35), 0 4px 14px rgba(0, 0, 0, 0.22);
  cursor: pointer; user-select: none; transition: border-color 0.12s, box-shadow 0.12s;
}
.pv-node:hover { border-color: var(--nm-card-hover); }
.pv-node.hot { border-color: rgba(232, 163, 61, 0.55); }
.pv-node.sel { border-color: var(--ide-focus); box-shadow: 0 0 0 2px color-mix(in srgb, var(--ide-focus) 45%, transparent), 0 4px 14px rgba(0, 0, 0, 0.3); }
.pv-node.root { background: linear-gradient(180deg, var(--pv-root), var(--pv-card)); }
.pv-node-head { display: flex; align-items: flex-start; gap: 8px; min-width: 0; }
.pv-ic {
  flex-shrink: 0; display: inline-flex; align-items: center; justify-content: center;
  width: 26px; height: 26px; border-radius: 6px; font-size: 15px; background: var(--pv-ic-bg); color: var(--pv-ic-fg);
}
.pv-ic.big { width: 32px; height: 32px; font-size: 18px; }
.tone-root .pv-ic, .pv-ic.tone-root { background: color-mix(in srgb, var(--nm-accent) 16%, transparent); color: var(--nm-accent-2); }
.tone-seek .pv-ic, .pv-ic.tone-seek { background: color-mix(in srgb, var(--nm-syn-type) 14%, transparent); color: var(--nm-syn-type); }
.tone-scan .pv-ic, .pv-ic.tone-scan { background: color-mix(in srgb, var(--nm-syn-string) 15%, transparent); color: var(--nm-syn-string); }
.tone-join .pv-ic, .pv-ic.tone-join { background: color-mix(in srgb, var(--nm-syn-control) 15%, transparent); color: var(--nm-syn-control); }
.tone-order .pv-ic, .pv-ic.tone-order { background: color-mix(in srgb, var(--nm-syn-code) 14%, transparent); color: var(--nm-syn-code); }
.tone-write .pv-ic, .pv-ic.tone-write { background: color-mix(in srgb, var(--nm-danger) 14%, transparent); color: var(--nm-error-fg); }
.pv-names { min-width: 0; flex: 1; }
.pv-op { font-weight: 600; font-size: 12.5px; color: var(--nm-card-text); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; line-height: 1.25; }
.pv-detail { font-size: 11px; color: var(--nm-text-dim); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.pv-warn { color: var(--nm-warn-fg); font-size: 15px; flex-shrink: 0; }
.pv-obj { font-family: var(--nm-mono); font-size: 10.5px; color: var(--nm-syn-type); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; min-height: 13px; }
.pv-foot { display: flex; align-items: center; gap: 8px; margin-top: auto; }
.pv-costbar { flex: 1; height: 5px; border-radius: 3px; background: var(--nm-card-chip); overflow: hidden; }
.pv-costbar span { display: block; height: 100%; border-radius: 3px; background: var(--pv-low); }
.sev-mid .pv-costbar span { background: var(--pv-mid); }
.sev-high .pv-costbar span { background: var(--pv-high); }
.pv-pct { font-size: 12px; font-weight: 700; min-width: 32px; text-align: right; font-variant-numeric: tabular-nums; color: var(--pv-ink); }
.sev-mid .pv-pct { color: var(--nm-git-modified); }
.sev-high .pv-pct { color: var(--nm-error-fg); }
.pv-stats { display: flex; justify-content: space-between; font-size: 10.5px; color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.pv-stats .off, dd.off { color: var(--nm-warn-fg); }
.pv-chip {
  position: absolute; right: -11px; top: 50%; transform: translateY(-50%);
  min-width: 20px; height: 20px; padding: 0 5px; border-radius: 10px; font: inherit; font-size: 11px; font-weight: 600;
  background: var(--pv-ic-bg); color: var(--pv-ink); border: 1px solid var(--nm-card-hover); cursor: pointer; line-height: 18px;
}
.pv-chip:hover { background: var(--ide-focus); border-color: var(--ide-focus); color: #fff; }

/* floating controls */
.pv-zoom {
  position: absolute; left: 12px; bottom: 12px; display: flex; align-items: center; gap: 1px; padding: 3px;
  background: var(--nm-float-bg); border: 1px solid var(--nm-border); border-radius: 8px; box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35);
}
.pv-zoom button {
  display: inline-flex; align-items: center; justify-content: center; height: 26px; min-width: 26px; padding: 0 6px;
  border: none; border-radius: 5px; background: transparent; color: var(--nm-text); cursor: pointer; font: inherit; font-size: 12px;
}
.pv-zoom button:hover { background: var(--nm-overlay-hover); }
.pv-zoom button.on { color: var(--nm-accent-2); }
.pv-zoom-pct { min-width: 48px !important; font-variant-numeric: tabular-nums; }
.pv-zoom-sep { width: 1px; height: 16px; background: var(--nm-border); margin: 0 3px; }
.pv-mini {
  position: absolute; right: 12px; bottom: 12px; background: var(--nm-mini-bg);
  border: 1px solid var(--nm-border); border-radius: 8px; box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35); cursor: crosshair; overflow: hidden;
}
.pv-mini-node { fill: var(--nm-mini-node); }
.pv-mini-node.sev-mid { fill: var(--pv-mini-mid); }
.pv-mini-node.sev-high { fill: var(--pv-mini-high); }
.pv-mini-view { fill: color-mix(in srgb, var(--ide-focus) 12%, transparent); stroke: var(--nm-accent); stroke-width: 1; }
.pv-hint { position: absolute; left: 50%; bottom: 14px; transform: translateX(-50%); font-size: 11px; color: var(--nm-card-hint); pointer-events: none; white-space: nowrap; }

/* properties panel */
.pv-props { width: 348px; flex-shrink: 0; border-left: 1px solid var(--nm-border); overflow: auto; background: var(--ide-sidebar); }
.pv-props-head { display: flex; align-items: center; gap: 10px; padding: 12px 10px 12px 14px; position: sticky; top: 0; background: var(--ide-sidebar); border-bottom: 1px solid var(--nm-border-soft); z-index: 1; }
.pv-props-title { flex: 1; min-width: 0; display: flex; flex-direction: column; }
.pv-props-title strong { font-size: 13.5px; color: var(--nm-text-strong); }
.pv-props-title span { font-size: 11.5px; color: var(--nm-text-dim); }
.pv-sec { padding: 10px 14px; border-bottom: 1px solid var(--nm-border-soft); }
.pv-sec h4 { margin: 0 0 8px; font-size: 10.5px; font-weight: 600; letter-spacing: 0.07em; text-transform: uppercase; color: var(--nm-text-dim); }
.pv-sec dl { display: grid; grid-template-columns: minmax(110px, 44%) 1fr; gap: 4px 10px; margin: 0; font-size: 12px; }
.pv-sec dt { color: var(--nm-text-dim); }
.pv-sec dd { margin: 0; color: var(--nm-text-strong); font-variant-numeric: tabular-nums; word-break: break-word; }
.pv-props-list dd { font-family: var(--nm-mono); font-size: 11.5px; color: var(--nm-text); }
.pv-bigbar { height: 6px; border-radius: 3px; background: var(--nm-card-chip); overflow: hidden; margin-bottom: 10px; }
.pv-bigbar span { display: block; height: 100%; background: var(--pv-low); }
.pv-bigbar.sev-mid span { background: var(--pv-mid); }
.pv-bigbar.sev-high span { background: var(--pv-high); }
.pv-callout {
  display: flex; gap: 8px; padding: 7px 9px; margin-bottom: 6px; font-size: 12px; line-height: 1.45; color: var(--pv-callout);
  background: color-mix(in srgb, var(--nm-warning) 8%, transparent); border: 1px solid color-mix(in srgb, var(--nm-warning) 25%, transparent); border-radius: 6px; word-break: break-word;
}
.pv-callout .el-icon { color: var(--nm-warn-fg); flex-shrink: 0; margin-top: 2px; }
.pv-code { display: block; font-family: var(--nm-mono); font-size: 11.5px; color: var(--nm-syn-type); word-break: break-all; }

/* raw */
.pv-raw { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.pv-raw-bar { display: flex; align-items: center; gap: 8px; padding: 6px 12px; border-bottom: 1px solid var(--nm-border-soft); }
.pv-raw > :deep(.ce) { flex: 1; }
</style>

<style>
/* Light theme: the plan's own colours (the rest are tokens, global.scss). */
html.light .pv {
  --pv-edge: #a7acb4;
  --pv-arrow: #9aa0a8;
  --pv-hot: #d4861c;
  --pv-badge-bg: #e3ebf8;
  --pv-badge-fg: #2c5aa0;
  --pv-badge-act-bg: #e2f3e5;
  --pv-badge-act-fg: #2f7a3c;
  --pv-root: #e9f1fb;
  --pv-ic-bg: #eceef1;
  --pv-ic-fg: #4b525c;
  --pv-ink: #2f343b;
  --pv-callout: #6b5300;
  --pv-mini-mid: #e3c55a;
  --pv-mini-high: #e58b8b;
}
</style>
