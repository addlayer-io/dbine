<script setup lang="ts">
import { computed, onBeforeUnmount, ref, shallowRef, watch } from 'vue';
import { useTranslation } from 'i18next-vue';
import { ElMessage } from 'element-plus';
import { save } from '@tauri-apps/plugin-dialog';
import type { AggFn, Cell, ResultColumn } from '../api/types';
import { pivotApi } from '../api/pivot';
import { chartApi } from '../api/chart';
import { errorKind, errorMessage } from '../api/client';
import { locale } from '../i18n';
import { gridFontSize } from '../composables/appearance';
import { numericColumns } from '../composables/chartShape';
import { fmtNumber } from '../composables/chartRender';
import { EXPORT_FORMATS, defaultOptions, exportApi, fileName, type ExportFormat } from '../composables/export';
import {
  PIVOT_MAX_FIELDS, PIVOT_MAX_VALUES, defaultPivot, resolvePivot, type PivotSettings, type PivotValue,
} from '../composables/pivotSettings';
import {
  columnHeads, groupLoaded, pivotAutoRuns, pivotMode, pivotRequest, pivotSheet, scaleShade, shapePivot, windowRange,
  type PivotData,
} from '../composables/pivot';

// A pivot table of a result set, for any engine: row fields, column fields
// and values (count, sum, average, minimum, maximum), with totals per row
// and column and an optional colour scale. Its numbers cover the WHOLE
// result: the loaded rows when they are all of it; otherwise its query runs
// again grouped (pivot_aggregate; a connection's only on "Calcular", a
// DataFrame SQL cell's on its own), or, when nothing can read the run again,
// the loaded rows marked partial. The data shaping is in composables/pivot.ts.

const props = defineProps<{
  columns: ResultColumn[];
  rows: Cell[][];
  truncated: boolean;
  totalRows: number;
  /** Settings to start from (by column name); defaults where they don't fit. */
  settings?: PivotSettings | null;
  /** What produced the rows: reading the whole result runs that query again.
   *  `notebookTab`: a DataFrame SQL cell's run, grouped by that tab's DuckDB. */
  source?: { connectionId: string; database: string; sql: string; notebookTab?: string } | null;
  /** Base name for the exported file. */
  title?: string;
}>();
/** Only on the user's changes. */
const emit = defineEmits<{ 'update:settings': [settings: PivotSettings] }>();

const { t } = useTranslation();
const n = (v: number) => v.toLocaleString(locale());
const FUNCS: AggFn[] = ['count', 'sum', 'avg', 'min', 'max'];

// -- settings ----------------------------------------------------------------------------------
const names = computed(() => props.columns.map((c) => c.name));
const numericCols = computed(() => numericColumns(props.rows, props.columns.length));
const conf = shallowRef<PivotSettings>(defaultPivot([], []));
watch(() => props.columns, () => {
  conf.value = props.settings ? resolvePivot(props.settings, names.value) : defaultPivot(names.value, numericCols.value);
}, { immediate: true });
function change(next: Partial<PivotSettings>) {
  conf.value = { ...conf.value, ...next };
  emit('update:settings', conf.value);
}
// A field picked on one side leaves the other; both sides hold at most PIVOT_MAX_FIELDS.
const rowFields = computed({
  get: () => conf.value.rows,
  set: (picked: string[]) => {
    const columns = conf.value.columns.filter((c) => !picked.includes(c));
    change({ rows: picked.slice(0, PIVOT_MAX_FIELDS - columns.length), columns });
  },
});
const colFields = computed({
  get: () => conf.value.columns,
  set: (picked: string[]) => {
    const rows = conf.value.rows.filter((c) => !picked.includes(c));
    change({ columns: picked.slice(0, PIVOT_MAX_FIELDS - rows.length), rows });
  },
});
const scale = computed({ get: () => conf.value.scale, set: (on: boolean) => change({ scale: on }) });
const rowLimit = computed(() => Math.max(1, PIVOT_MAX_FIELDS - conf.value.columns.length));
const colLimit = computed(() => Math.max(1, PIVOT_MAX_FIELDS - conf.value.rows.length));

/** A value's name: "Suma de ventas", "Cantidad de filas". */
function valueName(v: PivotValue): string {
  return v.column === null ? t('pivot:countRows') : t('results:chart.seriesName', { agg: t(`results:chart.agg.${v.func}`), column: v.column });
}
const adding = ref(false);
const newFunc = ref<AggFn>('sum');
/** The new value's column; '' is "(filas)" (count only). */
const newColumn = ref<string>('');
const columnChoices = computed(() => (newFunc.value === 'count'
  ? props.columns.map((c) => c.name)
  : numericCols.value.map((i) => props.columns[i].name)));
watch([newFunc, adding], () => {
  if (newFunc.value !== 'count' && !columnChoices.value.includes(newColumn.value)) newColumn.value = columnChoices.value[0] ?? '';
});
function addValue() {
  const column = newColumn.value === '' ? null : newColumn.value;
  if (column === null && newFunc.value !== 'count') return;
  if (!conf.value.values.some((v) => v.column === column && v.func === newFunc.value)) {
    change({ values: [...conf.value.values, { column, func: newFunc.value }] });
  }
  adding.value = false;
}
function removeValue(i: number) {
  change({ values: conf.value.values.filter((_, k) => k !== i) });
}

// -- data --------------------------------------------------------------------------------------
const request = computed(() => pivotRequest(conf.value));
const mode = computed(() => pivotMode({ rows: props.rows, total_rows: props.totalRows, truncated: props.truncated }, props.source));
const auto = computed(() => pivotAutoRuns(props.source));
/** The loaded rows grouped (the whole result, or a partial one). */
const loaded = computed<PivotData | null>(() => (mode.value !== 'whole' && request.value ? groupLoaded(props.columns, props.rows, request.value) : null));

const wholeKey = computed(() => (mode.value === 'whole' && request.value && props.source ? JSON.stringify([request.value, props.source]) : ''));
const fetched = shallowRef<{ key: string; data: PivotData } | null>(null);
/** "Calcular" was pressed (a connection's pivot runs again only after that). */
const asked = ref(false);
const running = ref(false);
const failed = ref<string | null>(null);
const cancelled = ref(false);
const baseId = `pivot-${crypto.randomUUID()}`;
let runId: string | null = null;
let seq = 0;
let timer: ReturnType<typeof setTimeout> | null = null;
/** Stop the pending run. A DataFrame SQL cell's runs on the notebook's
 *  session, which a cell may be using: only an explicit cancel stops it
 *  there; a superseded one finishes and is ignored. */
function stopRun() {
  if (timer) { clearTimeout(timer); timer = null; }
  if (runId) { const id = runId; runId = null; if (!props.source?.notebookTab) pivotApi.cancel(id).catch(() => {}); }
}
async function compute() {
  const key = wholeKey.value;
  const src = props.source;
  const req = request.value;
  if (!key || !src || !req) return;
  stopRun();
  asked.value = true;
  const k = ++seq;
  const id = `${baseId}-${k}`;
  runId = id;
  running.value = true;
  failed.value = null;
  cancelled.value = false;
  try {
    const data = await pivotApi.aggregate({ pivotId: id, connectionId: src.connectionId, database: src.database, query: src.sql, keys: req.keys, measures: req.measures, notebookTab: src.notebookTab });
    if (k === seq) fetched.value = { key, data };
  } catch (e) {
    if (k !== seq) return;
    if (errorKind(e) === 'cancelled') cancelled.value = true;
    else failed.value = errorMessage(e);
  } finally {
    if (k === seq) { running.value = false; if (runId === id) runId = null; }
  }
}
function cancel() {
  seq++;
  const tab = runId ? props.source?.notebookTab : undefined;
  if (tab) chartApi.cancelNotebook(tab).catch(() => {});
  stopRun();
  running.value = false;
  cancelled.value = true;
}
// A change of fields or of the query: computed again shortly after the last
// change (a cell's on its own; a connection's once "Calcular" was pressed).
watch(wholeKey, (key) => {
  failed.value = null;
  if (!key) { seq++; stopRun(); running.value = false; return; }
  if (fetched.value?.key === key) return;
  if (!auto.value && !asked.value) return;
  if (timer) clearTimeout(timer);
  // A cell's shows as running from now on (nothing to press).
  if (auto.value) { running.value = true; cancelled.value = false; }
  timer = setTimeout(() => { timer = null; void compute(); }, auto.value ? 250 : 400);
}, { immediate: true });
onBeforeUnmount(() => { seq++; stopRun(); });

const fresh = computed(() => (fetched.value && fetched.value.key === wholeKey.value ? fetched.value.data : null));
/** The groups shown: the loaded rows', or the whole result's once computed. */
const data = computed<PivotData | null>(() => (mode.value === 'whole' ? fresh.value : loaded.value));
const labels = computed(() => { void locale(); return { nul: t('results:chart.null'), others: t('results:chart.others') }; });
const table = computed(() => (data.value && request.value ? shapePivot(conf.value, request.value, data.value, labels.value) : null));
const sheetLabels = computed(() => { void locale(); return { total: t('pivot:total'), value: valueName }; });
const heads = computed(() => (table.value ? columnHeads(table.value, conf.value, sheetLabels.value) : []));

const note = computed(() => {
  const d = data.value;
  if (!d) return '';
  const parts: string[] = [];
  if (d.method === 'loaded') {
    parts.push(mode.value === 'partial'
      ? t('pivot:note.partial', { shown: n(props.rows.length), total: n(props.totalRows) })
      : t('pivot:note.loaded', { count: d.rows_scanned ?? 0, rows: n(d.rows_scanned ?? 0) }));
  } else if (d.method === 'server') {
    const duck = !!props.source?.notebookTab;
    parts.push(duck
      ? (d.rows_scanned === null ? t('results:chart.whole.duckdbNoCount') : t('results:chart.whole.duckdb', { count: d.rows_scanned, rows: n(d.rows_scanned) }))
      : t('results:chart.whole.server'));
  } else {
    parts.push(d.rows_scanned === null ? t('results:chart.whole.clientNoCount')
      : d.rows_capped ? t('results:chart.whole.capped', { rows: n(d.rows_scanned) })
      : t('results:chart.whole.client', { count: d.rows_scanned, rows: n(d.rows_scanned) }));
  }
  const tb = table.value;
  if (tb && tb.folded > 0) parts.push(t('pivot:note.others', { count: tb.folded, n: n(tb.folded) }));
  if (tb?.cut) parts.push(t('pivot:note.cut', { cells: n(tb.cap) }));
  if (tb?.dropped) parts.push(t('pivot:note.dropped'));
  return parts.join(' · ');
});
/** The numbers don't cover the whole result: say so in the warning colour. */
const warn = computed(() => mode.value === 'partial' || !!table.value?.dropped);

// -- the table (only the visible rows and columns are rendered) -----------------------------------
const rowH = computed(() => Math.round((gridFontSize.value * 22) / 12));
const KEY_W = 140;
const CELL_W = 110;
const nv = computed(() => conf.value.values.length);
const leftW = computed(() => KEY_W * conf.value.rows.length);
const headH = computed(() => rowH.value * Math.max(1, heads.value.length));
/** Rendered columns: each column key's values, then the row totals. */
const bodyCols = computed(() => (table.value ? (table.value.colKeys.length + (table.value.totals && conf.value.columns.length ? 1 : 0)) * nv.value : 0));
/** Rendered rows: each row key, then the total row. */
const totalRow = computed(() => !!table.value?.totals && conf.value.rows.length > 0);
const bodyRows = computed(() => (table.value ? table.value.rowKeys.length + (totalRow.value ? 1 : 0) : 0));
const body = ref<HTMLDivElement | null>(null);
const scroll = ref({ top: 0, left: 0, width: 0, height: 0 });
function onScroll() {
  const el = body.value;
  if (el) scroll.value = { top: el.scrollTop, left: el.scrollLeft, width: el.clientWidth, height: el.clientHeight };
}
const ro = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(onScroll);
watch(body, (el, old) => { if (old) ro?.unobserve(old); if (el) { ro?.observe(el); onScroll(); } }, { flush: 'post' });
onBeforeUnmount(() => ro?.disconnect());
const rowsShown = computed(() => windowRange(scroll.value.top, scroll.value.height, rowH.value, bodyRows.value));
const colsShown = computed(() => windowRange(scroll.value.left, scroll.value.width, CELL_W, bodyCols.value));
const rowIndexes = computed(() => range(rowsShown.value.from, rowsShown.value.to));
const colIndexes = computed(() => range(colsShown.value.from, colsShown.value.to));
function range(from: number, to: number) { return Array.from({ length: Math.max(0, to - from) }, (_, i) => from + i); }

/** Body column `c` → the column key it shows (or -1: the totals) and its value. */
function colOf(c: number) {
  const k = Math.floor(c / nv.value);
  const tb = table.value!;
  return { key: k < tb.colKeys.length ? k : -1, value: c % nv.value };
}
function cellValue(r: number, c: number): number | null | undefined {
  const tb = table.value!;
  const { key, value } = colOf(c);
  const isTotalRow = r >= tb.rowKeys.length;
  if (isTotalRow) return key < 0 ? tb.grand[value] : tb.colTotals[key][value];
  if (key < 0) return tb.rowTotals[r][value];
  const cell = tb.cells.get(r * tb.colKeys.length + key);
  return cell ? cell[value] : undefined;
}
function cellText(r: number, c: number) {
  const v = cellValue(r, c);
  return v === null || v === undefined ? '' : fmtNumber(v);
}
function isTotal(r: number, c: number) {
  return r >= table.value!.rowKeys.length || colOf(c).key < 0;
}
/** The "Otros" column (column values past 2,000, together): never shaded. */
function isOthers(c: number) {
  const tb = table.value!;
  return tb.others && colOf(c).key === tb.colKeys.length - 1;
}
function cellStyle(r: number, c: number) {
  const style: Record<string, string> = { top: `${r * rowH.value}px`, left: `${c * CELL_W}px`, width: `${CELL_W}px`, height: `${rowH.value}px` };
  if (scale.value && !isTotal(r, c) && !isOthers(c)) {
    const v = cellValue(r, c);
    const shade = scaleShade(v ?? null, table.value!.ranges[colOf(c).value] ?? null);
    if (shade !== null) style.background = `color-mix(in srgb, var(--nm-accent) ${Math.round(8 + 42 * shade)}%, transparent)`;
  }
  return style;
}
function rowLabel(r: number, i: number) {
  const tb = table.value!;
  if (r >= tb.rowKeys.length) return i ? '' : t('pivot:total');
  return tb.rowKeys[r][i] ?? '';
}

// -- export ------------------------------------------------------------------------------------
const FORMATS: ExportFormat[] = ['csv', 'xlsx'];
const formatLabel = (f: ExportFormat) => EXPORT_FORMATS.find((x) => x.id === f)!.label;
async function exportAs(format: ExportFormat) {
  const tb = table.value;
  if (!tb) return;
  const fmt = EXPORT_FORMATS.find((f) => f.id === format)!;
  const path = await save({ defaultPath: fileName(props.title || t('pivot:fileName'), format), filters: [{ name: fmt.filter, extensions: [fmt.ext] }] });
  if (!path) return;
  const sheet = pivotSheet(tb, conf.value, sheetLabels.value);
  try {
    const res = await exportApi.rows(path, defaultOptions(format, t('pivot:fileName')), sheet.columns, sheet.rows);
    const partial = warn.value || tb.cut;
    ElMessage.success(t(partial ? 'pivot:exportDonePartial' : 'pivot:exportDone', { count: res.rows, rows: n(res.rows) }));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
</script>

<template>
  <div class="pv">
    <div class="pv-controls">
      <span class="pv-lbl">{{ $t('pivot:rows') }}</span>
      <el-select
        v-model="rowFields" size="small" multiple collapse-tags collapse-tags-tooltip filterable
        :multiple-limit="rowLimit" style="width: 190px" :title="$t('pivot:maxFields', { n: PIVOT_MAX_FIELDS })"
      >
        <el-option v-for="c in names" :key="c" :label="c" :value="c" />
      </el-select>
      <span class="pv-lbl">{{ $t('pivot:columns') }}</span>
      <el-select
        v-model="colFields" size="small" multiple collapse-tags collapse-tags-tooltip filterable
        :multiple-limit="colLimit" style="width: 190px" :title="$t('pivot:maxFields', { n: PIVOT_MAX_FIELDS })"
      >
        <el-option v-for="c in names" :key="c" :label="c" :value="c" />
      </el-select>
      <span class="pv-lbl">{{ $t('pivot:values') }}</span>
      <el-tag v-for="(v, i) in conf.values" :key="`${v.func}:${v.column}`" size="small" closable class="pv-chip" @close="removeValue(i)">
        {{ valueName(v) }}
      </el-tag>
      <el-popover v-model:visible="adding" placement="bottom-start" trigger="click" :width="260">
        <template #reference>
          <el-button size="small" :disabled="conf.values.length >= PIVOT_MAX_VALUES">
            <el-icon><ei-plus /></el-icon>&nbsp;{{ $t('pivot:addValue') }}
          </el-button>
        </template>
        <div class="pv-add">
          <label class="pv-lbl">{{ $t('pivot:function') }}</label>
          <el-select v-model="newFunc" size="small">
            <el-option v-for="f in FUNCS" :key="f" :label="$t(`results:chart.agg.${f}`)" :value="f" />
          </el-select>
          <label class="pv-lbl">{{ $t('pivot:column') }}</label>
          <el-select v-model="newColumn" size="small" filterable>
            <el-option v-if="newFunc === 'count'" :label="$t('pivot:rowsOption')" value="" />
            <el-option v-for="c in columnChoices" :key="c" :label="c" :value="c" />
          </el-select>
          <el-button size="small" type="primary" :disabled="newFunc !== 'count' && !newColumn" @click="addValue">{{ $t('pivot:addValue') }}</el-button>
        </div>
      </el-popover>
      <el-checkbox v-model="scale" size="small" class="pv-scale" :title="$t('pivot:scaleTitle')">{{ $t('pivot:scale') }}</el-checkbox>
      <div class="nm-spacer" />
      <el-dropdown trigger="click" :disabled="!table" @command="exportAs">
        <el-button size="small" :disabled="!table" :title="$t('pivot:exportTitle')">
          <el-icon><ei-download /></el-icon>&nbsp;{{ $t('pivot:export') }}
        </el-button>
        <template #dropdown>
          <el-dropdown-menu>
            <el-dropdown-item v-for="f in FORMATS" :key="f" :command="f">{{ formatLabel(f) }}</el-dropdown-item>
          </el-dropdown-menu>
        </template>
      </el-dropdown>
    </div>
    <div v-if="mode === 'whole' && (running || failed || cancelled || note)" class="pv-note" :class="{ err: !!failed || (warn && !running) }">
      <template v-if="running">
        <el-icon class="is-loading"><ei-loading /></el-icon>
        <span>{{ $t('pivot:note.running') }}</span>
        <button class="pv-link" @click="cancel">{{ $t('common:cancel') }}</button>
      </template>
      <template v-else-if="failed">
        <el-icon><ei-warning-filled /></el-icon>
        <span class="pv-note-text nm-selectable">{{ $t('pivot:note.failed', { error: failed }) }}</span>
        <button class="pv-link" @click="compute">{{ $t('pivot:note.retry') }}</button>
      </template>
      <template v-else-if="cancelled && !note">
        <span>{{ $t('pivot:note.cancelled') }}</span>
      </template>
      <template v-else>
        <el-icon><ei-warning-filled v-if="warn" /><ei-data-analysis v-else /></el-icon>
        <span class="pv-note-text">{{ note }}</span>
        <button class="pv-link" @click="compute">{{ $t('pivot:note.refresh') }}</button>
      </template>
    </div>
    <div v-else-if="note" class="pv-note" :class="{ err: warn }">
      <el-icon><ei-warning-filled v-if="warn" /><ei-data-analysis v-else /></el-icon>
      <span class="pv-note-text">{{ note }}</span>
    </div>
    <div v-if="!conf.values.length" class="pv-empty nm-muted">{{ $t('pivot:pickValue') }}</div>
    <div v-else-if="mode === 'loaded' && !rows.length" class="pv-empty nm-muted">{{ $t('pivot:empty') }}</div>
    <div v-else-if="mode === 'whole' && !fresh" class="pv-empty pv-ask">
      <template v-if="!running && !failed">
        <span v-if="!auto" class="nm-muted">{{ $t('pivot:note.ask', { total: n(totalRows) }) }}</span>
        <el-button size="small" type="primary" @click="compute">{{ $t('pivot:note.compute') }}</el-button>
      </template>
    </div>
    <div v-else-if="table" class="pv-table" :style="{ '--pv-row-h': `${rowH}px` }">
      <div class="pv-corner" :style="{ width: `${leftW}px`, height: `${headH}px` }">
        <div v-for="(f, i) in conf.rows" :key="f" class="pv-key pv-field" :style="{ left: `${i * KEY_W}px`, top: `${headH - rowH}px`, width: `${KEY_W}px`, height: `${rowH}px` }" :title="f">{{ f }}</div>
      </div>
      <div class="pv-head" :style="{ left: `${leftW}px`, height: `${headH}px` }">
        <div class="pv-move" :style="{ transform: `translateX(${-scroll.left}px)` }">
          <template v-for="(row, h) in heads" :key="h">
            <div
              v-for="c in colIndexes" :key="`${h}:${c}`"
              class="pv-hcell" :class="{ tot: colOf(c).key < 0, grp: h < heads.length - 1 }"
              :style="{ top: `${h * rowH}px`, left: `${c * CELL_W}px`, width: `${CELL_W}px`, height: `${rowH}px` }"
              :title="row[c]"
            >{{ row[c] }}</div>
          </template>
        </div>
      </div>
      <div class="pv-left" :style="{ top: `${headH}px`, width: `${leftW}px` }">
        <div class="pv-move" :style="{ transform: `translateY(${-scroll.top}px)` }">
          <template v-for="r in rowIndexes" :key="r">
            <div
              v-for="(f, i) in conf.rows" :key="`${r}:${f}`"
              class="pv-key" :class="{ tot: r >= table.rowKeys.length }"
              :style="{ top: `${r * rowH}px`, left: `${i * KEY_W}px`, width: `${KEY_W}px`, height: `${rowH}px` }"
              :title="rowLabel(r, i)"
            >{{ rowLabel(r, i) }}</div>
          </template>
        </div>
      </div>
      <div ref="body" class="pv-body" :style="{ top: `${headH}px`, left: `${leftW}px` }" @scroll="onScroll">
        <div class="pv-space" :style="{ width: `${bodyCols * CELL_W}px`, height: `${bodyRows * rowH}px` }">
          <template v-for="r in rowIndexes" :key="r">
            <div
              v-for="c in colIndexes" :key="`${r}:${c}`"
              class="pv-cell" :class="{ tot: isTotal(r, c) }"
              :style="cellStyle(r, c)"
            >{{ cellText(r, c) }}</div>
          </template>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.pv { display: flex; flex-direction: column; flex: 1; min-height: 0; }
.pv-controls { display: flex; align-items: center; gap: 6px; padding: 6px 10px; border-bottom: 1px solid var(--nm-border-soft); flex-wrap: wrap; }
.pv-lbl { font-size: 11.5px; color: var(--nm-text-dim); margin-left: 4px; }
.pv-chip { max-width: 220px; }
.pv-scale { margin-left: 6px; height: 24px; }
.pv-scale :deep(.el-checkbox__label) { font-size: 11.5px; color: var(--nm-text-dim); }
.pv-add { display: grid; grid-template-columns: auto 1fr; gap: 6px 8px; align-items: center; }
.pv-add .pv-lbl { margin-left: 0; }
.pv-add .el-button { grid-column: 1 / -1; justify-self: end; }
.pv-note {
  display: flex; align-items: center; gap: 6px; padding: 3px 12px; font-size: 11.5px; color: var(--nm-text-dim);
  border-bottom: 1px solid var(--nm-border-soft); font-variant-numeric: tabular-nums;
}
.pv-note.err { color: var(--nm-warning); }
.pv-note-text { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.pv-link { flex-shrink: 0; border: 0; padding: 0; background: none; font: inherit; color: var(--nm-accent); cursor: pointer; }
.pv-link:hover { text-decoration: underline; }
.pv-empty { padding: 16px; }
.pv-ask { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
.pv-table {
  position: relative; flex: 1; min-height: 120px; overflow: hidden;
  font-size: var(--nm-grid-font-size); font-variant-numeric: tabular-nums;
}
.pv-corner, .pv-head, .pv-left { position: absolute; overflow: hidden; background: var(--ide-sidebar); }
.pv-corner { left: 0; top: 0; z-index: 2; border-right: 1px solid var(--nm-border); border-bottom: 1px solid var(--nm-border); }
.pv-head { top: 0; right: 0; z-index: 1; border-bottom: 1px solid var(--nm-border); }
.pv-left { left: 0; bottom: 0; z-index: 1; border-right: 1px solid var(--nm-border); }
.pv-move { position: relative; will-change: transform; }
.pv-body { position: absolute; right: 0; bottom: 0; overflow: auto; }
.pv-space { position: relative; }
.pv-hcell, .pv-key, .pv-cell {
  position: absolute; box-sizing: border-box; padding: 0 6px; line-height: var(--pv-row-h);
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap;
}
.pv-hcell { text-align: right; color: var(--nm-text-strong); font-weight: 600; border-right: 1px solid var(--nm-border-soft); }
/* A column field's label starts its group (the cells to its right are blank). */
.pv-hcell.grp { text-align: left; border-right: 0; }
.pv-key { color: var(--nm-text-strong); border-bottom: 1px solid var(--nm-border-soft); }
.pv-field { color: var(--nm-text-dim); font-weight: 600; border-bottom: 0; }
.pv-cell { text-align: right; border-right: 1px solid var(--nm-border-soft); border-bottom: 1px solid var(--nm-border-soft); }
.tot { font-weight: 700; }
</style>
