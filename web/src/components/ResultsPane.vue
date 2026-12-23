<script setup lang="ts">
import { arrivalOrder } from '../composables/arrivalOrder';
import type { GridState, PaneState } from '../composables/paneState';
import { computed, defineAsyncComponent, markRaw, nextTick, onBeforeUnmount, onMounted, reactive, ref, toRaw, watch, shallowRef } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { listOf, locale } from '../i18n';
import { tb } from '../i18n/backend';
import { save } from '@tauri-apps/plugin-dialog';
import { api, errorMessage } from '../api/client';
import type { Cell, DeletePreview, ImpactNode, Message, MessageLevel, ObjectRef, QueryOutcome, ResultColumn, SortKey, StatementResult } from '../api/types';
import { sortRows } from '../composables/gridSort';
import { buildChanges, buildInsertBytes, buildInserts, inferColumnSources, inferTarget, keysFromStatement, resolveEditing, resultStatement, rowKey, skippedKeyColumns, type BytesOf, type EditSetup, type Edits, type ExactKeys, type ScriptValue } from '../composables/gridEdit';
import { rowKeyOf, takeRowKeys } from '../composables/rowKeys';
import ResultGrid from './ResultGrid.vue';
import GridSearchBar from './GridSearchBar.vue';
import { useGridSearch } from '../composables/useGridSearch';
import { filteredView, keyedIn, placeIn, rowAt, setIn, type Spot } from '../composables/gridSearch';
import {
  SKIP_REASONS, applyChanges, areaSize, columnPlan, remapRows, replacer, runReplace, undoChanges,
  type Area, type Change, type ReplacePass, type ReplaceScope, type ReplaceTally, type SkipReason, type UndoEntry,
} from '../composables/gridReplace';
import { cancelWholeRead, readWholeResult } from '../composables/wholeResult';
import { confirmBox } from '../composables/confirm';
import AddDocumentDialog from './AddDocumentDialog.vue';
import JsonTreeView from './JsonTreeView.vue';
import PlanView from './PlanView.vue';
import ChartView from './ChartView.vue';
import type { AggregateInfo, ChartPoints, ChartSettings, ChartState, MapSettings } from '../composables/chartSettings';
import { detectSpatial } from '../composables/geo';
import { wholeChartByDefault } from '../composables/chartWhole';
// Leaflet and the base map load only when a map is shown.
const MapView = defineAsyncComponent(() => import('./MapView.vue'));
const PivotView = defineAsyncComponent(() => import('./PivotView.vue'));
import type { PivotSettings } from '../composables/pivotSettings';
import ExportDialog, { type ExportSource } from './ExportDialog.vue';
import type { MultiDbExport } from '../composables/multiDbParts';
import { describe as describeFilter, type ColumnFilter, type FilterState } from '../composables/gridFilter';
import { actionLabel, childFilters, impactRows, impactText, showsImpact, tableLabel } from '../composables/deletePreview';
import { EXPORT_FORMATS, defaultOptions, exportApi, fileName, type ExportFormat } from '../composables/export';
import { inCodeEditor, isMac, isSaveShortcut, modalOpen } from '../composables/shortcuts';
import { bindingLabel, registerCommand } from '../composables/commands';
import { inFocusedEditor } from '../stores/editorGroups';
import { startTask, useTasksStore, type TaskHandle } from '../stores/tasks';
import { useConnectionsStore } from '../stores/connections';
import { findTable, jumpFilters, linksFor, openFiltered, relationsSchema, type FkLink, type GridLinks } from '../composables/fkJump';
import { billedFirstRows, cellHints, LOOKUP_LIMIT, lookupCacheKey, validatorEnums, VALIDATOR_DRIVERS, type CellHint, type LookupHint } from '../composables/cellPicker';
import { lookupRows } from '../api/lookup';
import { uniqueKey, type CellSource } from '../composables/cellSource';
import { cellQuery, indexMetric, searchableColumns, similarRequest, tableHints } from '../composables/vectorSearch';
import type { TableSchema } from '../api/schema-types';
import { vectorSearchQuery } from '../api/vectorSearch';
import { newQuery } from '../composables/actions';
import { rememberSearch, searchOf } from '../composables/vectorSearchRuns';
import VectorSearchStats from './VectorSearchStats.vue';
import VectorSearchDialog from './VectorSearchDialog.vue';
import { rowsForScripts, scriptValue, vectorMeta } from '../composables/vector';
import { badge as countBadge, totalUnknown, type CountState } from '../composables/rowCount';

// What a run produced: one sub-tab per result set, "Plan de ejecución" when
// the run asked for plans, and "Mensajes" (server messages, affected rows,
// the error). Opens on the error, else the plan when there's no data.

const props = defineProps<{
  outcome: QueryOutcome | null;
  running: boolean;
  /** What produced the outcome, so an export can run it again for every row
   *  (not a DataFrame SQL cell's, `notebookTab`: only its chart uses it). */
  source?: { connectionId: string; database: string; sql: string; notebookTab?: string } | null;
  /** Base name for exported files. */
  title?: string;
  /** Driver's SQL dialect (identifier quoting of SQL exports). */
  dialect?: string;
  /** The table the rows come from, when known (copy as SQL / Mongo). */
  table?: { schema: string | null; name: string } | null;
  /** Its key columns (copy as SQL UPDATEs). */
  keyColumns?: string[];
  /** Where edited cells' UPDATE code comes from: the tab's table, or the
   *  query (`script`) the rows came from. */
  editSource?: { connectionId: string; database: string; language: string; target?: ObjectRef | null; script?: string } | null;
  /** The statement each result came from (by result index), when the results
   *  are only some of the script's (the others went to named result tabs):
   *  "Exportar todo", editing, the foreign-key jumps and the chart's whole
   *  result read that statement instead of the whole script. */
  resultSql?: (string | null)[] | null;
  /** The parent's own filter and sort of the rows (a table's data whose
   *  engine can't apply them): a cut result read whole again for "Reemplazar
   *  todo" gets them too. */
  localRows?: ((columns: ResultColumn[], rows: Cell[][]) => Cell[][]) | null;
  /** Column filters under the headers (a table's data). */
  filterable?: boolean;
  filters?: Record<string, FilterState>;
  /** A table's data: the parent sorts (on the server) and this is its sort;
   *  a header click emits `sort`. Absent (a query's results): a header
   *  click sorts the loaded rows here. */
  sort?: SortKey[];
  /** The editor's line of the script's first line, minus one: messages then
   *  show "Línea N" and a click on one emits `goto`. Absent: no lines. */
  lineOffset?: number | null;
  /** The parent shows the run's status (time, rows) itself. */
  hideStatus?: boolean;
  /** Sub-tab names by result index (a run on several databases: the merged
   *  grid, or each database's result). Absent: "Resultado N". */
  labels?: string[] | null;
  /** A run on several databases (no `source`): what exporting each result
   *  whole runs again, by result index (null: only the rows it has). */
  multiExport?: { connectionId: string; sql: string; sets: (MultiDbExport | null)[] } | null;
  /** The view to start in (a notebook cell's saved one). Absent: the grid,
   *  or the JSON tree a document engine remembers. */
  initialView?: View;
  /** Chart settings to start from (by column name); `update:chartSettings`
   *  emits the user's changes with the plotted points. */
  chartSettings?: ChartSettings | null;
  /** Points kept with those settings (a whole-result aggregate) and how they were computed. */
  chartPoints?: ChartPoints | null;
  chartAggregate?: AggregateInfo | null;
  /** Changes when the chart shown is another one (a notebook cell's charts). */
  chartKey?: string | number;
  /** The map view's source to start from (by column name). */
  mapSettings?: MapSettings | null;
  /** The pivot table's settings to start from (by column name). */
  pivotSettings?: PivotSettings | null;
  /** How this pane looked before its tab was paused (pauseRuns.ts): it
   *  starts that way. Read once, with the outcome already there. */
  restore?: PaneState | null;
  /** The query editor's tab: a read that stopped at the display cap
   *  ("5.000+") is counted on click, on this session, and the total also
   *  goes to the stored run and the history entry given. Absent: no count. */
  counter?: { sessionId: string; storeRun?: string | null; historyId?: number | null } | null;
}>();
const emit = defineEmits<{
  'update:view': [view: View];
  'update:chartSettings': [state: ChartState];
  'update:mapSettings': [settings: MapSettings];
  'update:pivotSettings': [settings: PivotSettings];
  /** "Agregar a la query": the generated DELETE / UPDATE code. */
  script: [code: string];
  filter: [column: string, state: FilterState | null];
  /** A header click on a table's data (see the `sort` prop). */
  sort: [keys: SortKey[]];
  /** The edits were saved (run) on the server: a table's data reloads. */
  applied: [];
  /** A message's line was clicked: where it is in the script that ran
   *  (`offset`, a JS index, when known; `line` 1-based). */
  goto: [at: { offset: number | null; line: number | null }];
}>();

const { t } = useTranslation();

const sets = computed(() => (props.outcome?.results ?? []).map((r, i) => ({ ...r, i })).filter((r) => r.columns.length));

// -- the total of a read stopped at the cap: "5.000+", counted on click (composables/rowCount.ts) --
/** Counts asked here, by result index; a new outcome starts with none. */
const counts = ref<Record<number, CountState>>({});
watch(() => props.outcome, () => { counts.value = {}; });
const canCount = computed(() => !!props.counter && !!props.source && !props.source.notebookTab);
function badgeOf(i: number) {
  const r = props.outcome?.results[i];
  if (!r) return { text: '', action: null, tip: null };
  return countBadge(r, counts.value[i], canCount.value, (n) => n.toLocaleString(locale()), t);
}
function onBadge(i: number) {
  const b = badgeOf(i);
  if (b.action === 'count') void countTotal(i);
  else if (b.action === 'cancel' && props.counter) api.cancelQuery(props.counter.sessionId).catch(() => {});
}
function forget(i: number) {
  const { [i]: _, ...rest } = counts.value;
  counts.value = rest;
}
/** Count result `i` on the tab's session: by its own statement, which the
 *  backend checks only reads. On error the badge goes back to "5.000+" and
 *  the error joins the messages; a cancel just puts it back. */
async function countTotal(i: number) {
  const o = props.outcome;
  const r = o?.results[i];
  const src = props.source;
  const c = props.counter;
  if (!o || !r || !src || !c || src.notebookTab) return;
  const sqlOf = (k: number) => props.resultSql?.[k] ?? src.sql;
  const sql = sqlOf(i);
  // Which of its statement's results it is: what the statement gives again.
  const set = o.results.slice(0, i).filter((x, k) => x.statement === r.statement && sqlOf(k) === sql).length;
  counts.value = { ...counts.value, [i]: { counting: true } };
  try {
    const res = await api.countResult({
      sessionId: c.sessionId, connectionId: src.connectionId, database: src.database, sql,
      statement: r.statement ?? null, set, columns: r.columns.map((x) => x.name),
      storeRun: c.storeRun ?? null, resultIndex: i, historyId: c.historyId ?? null, shownTotal: r.total_rows,
    });
    if (props.outcome !== o) return;
    if (res.total == null) {
      forget(i);
      return;
    }
    r.total_rows = res.total;
    r.total_exact = true;
    counts.value = { ...counts.value, [i]: { counted: res.total } };
  } catch (e) {
    if (props.outcome !== o) return;
    forget(i);
    o.log = [...(o.log ?? []), { level: 'error', text: errorMessage(e), statement: r.statement ?? null, code: null, line: null }];
  }
}
const active = ref<number | 'messages' | 'plan'>(0);
/** How the current result set is shown. Document engines remember table or
 *  JSON tree between results (a per-viewer preference). */
export type View = 'table' | 'chart' | 'tree' | 'map' | 'pivot';
const VIEW_KEY = 'dbine.resultsView.json';
/** Results of a document engine: JSON consoles, and Weaviate's GraphQL. */
const documentLanguage = (l: string | undefined) => l === 'json' || l === 'graphql';
const documents = computed(() => documentLanguage(props.editSource?.language));
function savedView(): View {
  try { return documents.value && localStorage.getItem(VIEW_KEY) === 'tree' ? 'tree' : 'table'; } catch { return 'table'; }
}
const show = ref<View>(props.initialView ?? savedView());
// A query tab knows its engine once a script ran: the saved view applies then.
watch(documents, (d) => { if (d && show.value === 'table' && !props.initialView) show.value = savedView(); });
function setView(v: View) {
  if (show.value !== v) emit('update:view', v);
  show.value = v;
  if (documents.value && v !== 'chart' && v !== 'map' && v !== 'pivot') {
    try { localStorage.setItem(VIEW_KEY, v); } catch { /* storage off */ }
  }
}
/** The user picked a sub-tab during this outcome. */
const picked = ref(false);
function pick(v: number | 'messages' | 'plan') {
  active.value = v;
  picked.value = true;
}
// A live run (statement by statement) starts on the messages; the first
// result set to arrive takes over unless the user chose a sub-tab.
watch(() => sets.value.length, (n, old) => {
  if (props.running && !old && n && active.value === 'messages' && !picked.value) active.value = sets.value[0].i;
});

watch(
  () => props.outcome,
  (o) => {
    picked.value = false;
    if (!o) return;
    active.value = o.error && !o.plans.length ? 'messages'
      : o.plans.length && !sets.value.length ? 'plan'
      : sets.value.length ? sets.value[0].i
      : 'messages';
  },
);

const current = computed(() => (typeof active.value === 'number' ? props.outcome?.results[active.value] ?? null : null));
/** The result's spatial columns (or a latitude / longitude pair): the "Mapa"
 *  view is offered only when there's one. */
const spatial = computed(() => {
  const c = current.value;
  if (!c?.rows.length) return null;
  const d = detectSpatial(c.columns, c.rows);
  return d.geometry.length || d.lat !== null ? d : null;
});
/** The map view asked for on a result without anything to map: the grid. */
const view = computed<View>(() => (show.value === 'map' && !spatial.value ? 'table' : show.value));

// -- editing (the changes become DELETE / UPDATE code; nothing runs) --------------------
const edits = reactive<Record<number, Edits>>({});
/** Rows marked for deletion, per result set. */
const deletes = reactive<Record<number, Set<number>>>({});
/** New rows at the end of the grid, per result set: column index → value
 *  (cells left out take the column's default). */
const added = reactive<Record<number, Record<number, Cell>[]>>({});
/** Documents (or rows) typed in "Agregar documento", pending. */
const docs = ref<Record<string, unknown>[]>([]);
/** The cells holding bytes the user gave as such ("Cargar desde archivo…"
 *  as bytes), by the object of their row's edits (or new row's cells): it
 *  follows its row through a sort, and goes with it. The changes mark them
 *  (`binary`) so the driver writes bytes, an empty file too, and doesn't
 *  guess from the text. */
const bytesCells = new WeakMap<object, Set<number>>();
/** Each row's exact key values the driver gave (`row_keys`: MongoDB's
 *  compound `_id`), taken once per result as it arrives and bound to the
 *  row itself (composables/rowKeys): never re-read by place, so an outcome
 *  handed back after a local sort or an applied delete keys each row by
 *  its own document. */
watch(
  () => [props.outcome, props.outcome?.results.length] as const,
  ([o]) => { for (const r of o?.results ?? []) takeRowKeys(r); },
  { immediate: true },
);
const exactKeys: ExactKeys = rowKeyOf;
const bytesOf: BytesOf = (cells) => bytesCells.get(toRaw(cells));
function markBytes(cells: Record<number, Cell>, c: number, bytes: boolean) {
  const raw = toRaw(cells);
  const set = bytesCells.get(raw);
  if (bytes) {
    if (set) set.add(c);
    else bytesCells.set(raw, new Set([c]));
  } else set?.delete(c);
}
watch(() => props.outcome, () => {
  for (const k of Object.keys(edits)) delete edits[Number(k)];
  for (const k of Object.keys(deletes)) delete deletes[Number(k)];
  for (const k of Object.keys(added)) delete added[Number(k)];
  docs.value = [];
});
const currentEdits = computed(() => (typeof active.value === 'number' ? edits[active.value] ?? {} : {}));
const currentDeletes = computed(() => (typeof active.value === 'number' ? deletes[active.value] ?? new Set<number>() : new Set<number>()));
/** The edits that count: a row marked for deletion drops its own. */
const liveEdits = computed(() => Object.entries(currentEdits.value).filter(([r]) => !currentDeletes.value.has(Number(r))));
const editCount = computed(() => liveEdits.value.reduce((n, [, r]) => n + Object.keys(r).length, 0));
const editRows = computed(() => liveEdits.value.length);
const deleteCount = computed(() => currentDeletes.value.size);
const currentAdded = computed(() => (typeof active.value === 'number' ? added[active.value] ?? [] : []));
const newCount = computed(() => currentAdded.value.length + docs.value.length);
const pending = computed(() => editCount.value + deleteCount.value + newCount.value > 0);
// -- sort ------------------------------------------------------------------------------
/** A query's results sorted on the loaded rows, per result set. */
const localSort = reactive<Record<number, SortKey[]>>({});
/** Each result set's rows in the order they arrived ("no sort" again). */
const arrived = arrivalOrder<Cell[]>();
/** Bumped on each local sort: the rows are replaced in the result object,
 *  which needn't be reactive. */
const sortTick = ref(0);
watch(() => props.outcome, () => {
  for (const k of Object.keys(localSort)) delete localSort[Number(k)];
});
const gridSort = computed(() => props.sort ?? (typeof active.value === 'number' ? localSort[active.value] ?? [] : []));
/** Sorted here, on the loaded rows of a cut result: the banner says so. */
const sortedLoaded = computed(() => !props.sort && !!current.value?.truncated && gridSort.value.length > 0);
function onSort(keys: SortKey[]) {
  if (props.sort) { emit('sort', keys); return; }
  const r = current.value;
  const i = active.value;
  if (!r || typeof i !== 'number') return;
  const before = r.rows;
  // No keys: back to the arrival order.
  const after: Cell[][] = keys.length ? sortRows(before, r.columns, keys) : arrived.of(before);
  arrived.moved(before, after);
  // Pending edits and deletions follow their rows; new rows stay at the end.
  const at = new Map(after.map((row, k) => [row, k]));
  const move = (k: number) => (k < before.length ? at.get(before[k]) ?? k : k);
  if (edits[i]) edits[i] = Object.fromEntries(Object.entries(edits[i]).map(([k, v]) => [move(Number(k)), v]));
  if (deletes[i]) deletes[i] = new Set([...deletes[i]].map(move));
  r.rows = after;
  localSort[i] = keys;
  sortTick.value++;
}

/** The grid's rows: the result's, then the new ones (blank: the grid shows
 *  their cells as the column default until set). */
const gridRows = computed(() => {
  void sortTick.value;
  const r = current.value;
  if (!r) return [];
  const n = currentAdded.value.length;
  if (!n) return r.rows;
  const blank: Cell[] = r.columns.map(() => null);
  return r.rows.concat(Array.from({ length: n }, () => blank));
});
/** The edits the grid shows: the result rows' and the new rows' values. */
const gridEdits = computed<Edits>(() => {
  const n = currentAdded.value.length;
  if (!n || !current.value) return currentEdits.value;
  const base = current.value.rows.length;
  const out: Edits = { ...currentEdits.value };
  currentAdded.value.forEach((cells, k) => { out[base + k] = cells; });
  return out;
});

// -- search (the bar over the grid, issue #142) --------------------------------------------------
/** The search over the current result's loaded rows, in the grid's order
 *  (a local sort searches again). New rows aren't searched. */
const finder = reactive(useGridSearch(() => {
  void sortTick.value;
  const r = current.value;
  // The pending edits too: a replaced value is searched as it now reads.
  const i = active.value;
  return r && view.value === 'table' ? { rows: r.rows, columns: r.columns, edits: typeof i === 'number' ? edits[i] ?? null : null } : null;
}));
/** "Solo filas con coincidencias": the rows the grid shows, as indexes into
 *  `gridRows` (the matching ones, then the new rows); null: all of them. */
const searchView = computed<number[] | null>(() => {
  const shown = finder.rowsShown;
  return shown ? filteredView(shown, current.value?.rows.length ?? 0, currentAdded.value.length) : null;
});
/** The grid's row `p` as an index into `gridRows` (what edits use), and back
 *  (-1: not shown). */
const toFull = (p: number) => rowAt(searchView.value, p);
const toView = (i: number) => placeIn(searchView.value, i);
const shownRows = computed(() => {
  const v = searchView.value;
  const all = gridRows.value;
  return v ? v.map((i) => all[i]) : all;
});
const shownEdits = computed<Edits>(() => keyedIn(searchView.value, gridEdits.value));
const shownDeletes = computed(() => setIn(searchView.value, currentDeletes.value));
/** The result rows "Solo filas" leaves, for the export's "filas de la búsqueda". */
const searchFound = computed(() => {
  const s = finder.rowsShown;
  const r = current.value;
  return s && r ? Array.from(s, (i) => r.rows[i]) : null;
});
/** The match the search is on, in the grid's rows. */
const searchCurrent = computed(() => {
  const s = finder.at;
  if (!s) return null;
  const p = toView(finder.rowOf(s));
  return p >= 0 ? { r: p, c: s.c } : null;
});
/** Marks beside the scroll bar: not when only matching rows show. */
const searchMarks = computed(() => (finder.onlyRows ? null : finder.markRows));
const searchBar = ref<InstanceType<typeof GridSearchBar> | null>(null);
const findKey = isMac ? '⌘F' : 'Ctrl+F';
function goMatch(dir: 1 | -1) {
  const s = finder.go(dir);
  if (!s) return;
  const p = toView(finder.rowOf(s));
  if (p >= 0) grid.value?.goTo(p, s.c);
}
// Other rows in the grid (the row filter on or off): back to the current match.
watch(searchView, () => nextTick(() => {
  const c = searchCurrent.value;
  if (c) grid.value?.goTo(c.r, c.c);
}));
function openSearch() {
  if (!current.value || view.value !== 'table') return;
  finder.show();
  nextTick(() => searchBar.value?.focus());
}
/** ⌘F (Ctrl+F) with the focus in the pane opens the search; the document
 *  view has its own (it takes the key first). */
function onPaneKey(e: KeyboardEvent) {
  if (e.defaultPrevented || e.altKey || e.shiftKey || !(isMac ? e.metaKey : e.ctrlKey) || e.key.toLowerCase() !== 'f') return;
  if (view.value !== 'table' || !current.value) return;
  e.preventDefault();
  openSearch();
}

/** The current result's own statement (`resultSql`), and its place among
 *  that statement's results: by index (an export runs the statement and
 *  takes that one) and among those with rows (the SELECT behind it). The
 *  results of one statement with texts of their own (a DAX `EVALUATE` with
 *  its `DEFINE`) each run theirs. */
const own = computed(() => {
  const i = active.value;
  const sql = typeof i === 'number' ? props.resultSql?.[i] : null;
  const results = props.outcome?.results ?? [];
  if (!sql || typeof i !== 'number' || !results[i]) return null;
  const before = results.slice(0, i).filter((r, k) => r.statement === results[i].statement && props.resultSql?.[k] === sql);
  return { sql, index: before.length, set: before.filter((r) => r.columns.length).length };
});
/** The statement the current result came from, for editing: the one at
 *  its place in the script, or in a batch or a script run whole the query
 *  it maps to, by the engine's way of running scripts
 *  (gridEdit.resultStatement); or why that can't be told. A named result's
 *  tab too: its script is its statement's text, its places in it. */
function scriptOf(script: string | undefined): { script: string; pos: number; anchored: boolean; firstOfBatch?: boolean } | { reason: string } {
  const i = active.value;
  const o = props.outcome;
  if (typeof i !== 'number' || !o) return { reason: t('core:gridEdit.resultUnknown') };
  const mode = props.editSource ? conns.driverOf(props.editSource.connectionId)?.script_mode ?? 'whole' : 'whole';
  return resultStatement(script ?? '', o.results, i, props.editSource?.language ?? 'sql', props.dialect ?? '', o.errors ?? [], mode);
}

/** How the current result can be edited, or why not. */
const setup = ref<EditSetup | string | null>(null);
let setupSeq = 0;
// Keyed by content: the parent builds `editSource` inline (a new object each
// render), watching its identity would loop.
const editKey = computed(() => {
  const e = props.editSource;
  return e ? JSON.stringify([e.connectionId, e.database, e.language, e.target ?? null, e.script ?? '', own.value?.sql ?? null]) : '';
});
watch(
  () => [editKey.value, active.value, props.outcome] as const,
  async () => {
    const seq = ++setupSeq;
    setup.value = null;
    const src = props.editSource;
    const r = current.value;
    if (!src || !r || typeof active.value !== 'number') return;
    let target = src.target ?? null;
    // A batch's first query: its key has to be its own columns (a query
    // without a FROM of its own would read a glued statement's).
    let firstQuery: { script: string; pos: number } | null = null;
    if (!target) {
      const st = scriptOf(src.script);
      if ('reason' in st) { setup.value = st.reason; return; }
      const inferred = inferTarget(st.script, st.pos, src.language, props.dialect ?? '', st.anchored);
      if (!inferred.target) { setup.value = inferred.reason; return; }
      target = inferred.target;
      if (st.firstOfBatch) firstQuery = st;
    }
    try {
      const res = await resolveEditing(src.connectionId, src.database, target, r.columns.map((c) => c.name));
      if (seq !== setupSeq) return;
      const keys = typeof res === 'string' ? null : res.all ? r.columns.map((c) => c.name) : res.keyColumns;
      if (firstQuery && keys && !keysFromStatement(firstQuery.script, firstQuery.pos, props.dialect ?? '', keys)) {
        setup.value = t('core:gridEdit.resultUnknown');
        return;
      }
      setup.value = res;
    } catch (e) {
      if (seq === setupSeq) setup.value = errorMessage(e);
    }
  },
  { immediate: true },
);
// -- jumps by foreign key (composables/fkJump) ---------------------------------------------
// Where the result's table is known (a table's data, or a query on one
// table whose columns map to its own) and the engine reports foreign keys.
const conns = useConnectionsStore();
const links = ref<GridLinks | null>(null);
let linksSeq = 0;
watch(
  () => [editKey.value, active.value, props.outcome] as const,
  async () => {
    const seq = ++linksSeq;
    links.value = null;
    const src = props.editSource;
    const r = current.value;
    if (!src || !r || typeof active.value !== 'number') return;
    if (!conns.driverOf(src.connectionId)?.capabilities.foreign_keys) return;
    const from = resultTable();
    if (!from) return;
    try {
      const tables = await relationsSchema(src.connectionId, src.database);
      if (seq !== linksSeq) return;
      const found = linksFor(tables, from.target, r.columns.map((c) => c.name), from.source);
      links.value = found.parents.length || found.children.length ? found : null;
    } catch {
      // No relations to offer: the grid works as before.
    }
  },
  { immediate: true },
);
/** The table the result's rows come from and which of its columns each
 *  result column is: a table's data as is, a query's as inferred. */
function resultTable(): { target: ObjectRef; source: (name: string) => string | null } | null {
  const src = props.editSource;
  if (!src) return null;
  if (src.target) return { target: src.target, source: (n) => n };
  const st = scriptOf(src.script);
  if ('reason' in st) return null;
  const target = inferTarget(st.script, st.pos, src.language, props.dialect ?? '', st.anchored).target;
  const source = inferColumnSources(st.script, st.pos, props.dialect ?? '');
  return target && source ? { target, source } : null;
}
// The cell editor's list (composables/cellPicker): a foreign key's rows and
// an enum's values per column, built on the result's first edit from the
// cached schema (never read for it on a billed engine without foreign keys;
// MongoDB's family reads only the edited collection's validator).
const hints = shallowRef<Record<number, CellHint> | null>(null);
let hintsSeq = 0;
let hintsAsked = false;
watch(() => [editKey.value, active.value, props.outcome] as const, () => {
  hintsSeq++;
  hintsAsked = false;
  hints.value = null;
});
async function ensureHints() {
  if (hintsAsked) return;
  hintsAsked = true;
  const seq = hintsSeq;
  const src = props.editSource;
  const r = current.value;
  const s = setup.value;
  const info = src ? conns.driverOf(src.connectionId) : undefined;
  const caps = info?.capabilities;
  const from = resultTable();
  if (!src || !r || !s || typeof s === 'string' || !info || !caps || !from) return;
  if (caps.billed_metadata && !caps.foreign_keys) return;
  try {
    // Without foreign keys only the edited collection's enums count: its definition, not the
    // database's structure, which samples every collection.
    const validator = !caps.foreign_keys && VALIDATOR_DRIVERS.has(info.id);
    const tables = validator ? [] : await relationsSchema(src.connectionId, src.database);
    const table = validator
      ? validatorEnums(await api.getDefinition(src.connectionId, src.database, s.target), s.target) ?? undefined
      : findTable(tables, s.target);
    if (seq !== hintsSeq) return;
    const found = cellHints({
      table, columns: r.columns.map((c) => c.name), source: from.source, links: links.value,
      parentOf: (l) => findTable(tables, l.table), dialect: props.dialect ?? '', billed: !!caps.billed_metadata,
    });
    hints.value = Object.keys(found).length ? found : null;
  } catch {
    // No list: the editor stays a plain input.
  }
}
function lookupFor(hint: LookupHint, search: string) {
  const src = props.editSource;
  if (!src) return Promise.resolve(null);
  const read = () => lookupRows(src.connectionId, src.database, hint.link.table, hint.keyColumns, hint.label, search, LOOKUP_LIMIT);
  // A billed engine's first rows: one read per table and label while fresh, not one per editor.
  if (!hint.billed || search) return read();
  return billedFirstRows.get(lookupCacheKey(src.connectionId, src.database, hint.link.table, hint.keyColumns, hint.label), read);
}
// -- the value viewer's whole reads (composables/cellSource) ---------------------------------
// Where a cut cell is read whole: the result's table (as editing found it),
// its columns' place in the table, and the key that finds one row: the
// primary key, else a unique key from the relations the links already read
// (no read of its own). Engines without `cell_value` say so.
const cellSource = ref<CellSource | null>(null);
let cellSeq = 0;
watch(
  () => [editKey.value, active.value, props.outcome, setup.value] as const,
  async () => {
    const seq = ++cellSeq;
    cellSource.value = null;
    const src = props.editSource;
    const r = current.value;
    const st = setup.value;
    if (!src || !r || typeof active.value !== 'number' || st === null) return;
    const driver = conns.driverOf(src.connectionId);
    const engine = driver?.name ?? '';
    const engineNo = driver?.supports_cell_value ? null : t('results:viewer.reasons.engine', { engine });
    const base = { connectionId: src.connectionId, database: src.database, dialect: props.dialect ?? '', engine, binaryEdits: !!driver?.writes_binary_hex, exactKeys };
    if (typeof st === 'string') {
      cellSource.value = { ...base, table: null, columnOf: (n) => n, keyColumns: null, noRead: engineNo ?? st };
      return;
    }
    let columnOf: (name: string) => string | null = (n) => n;
    if (!src.target) {
      const st = scriptOf(src.script);
      if (!('reason' in st)) columnOf = inferColumnSources(st.script, st.pos, props.dialect ?? '') ?? columnOf;
    }
    let keyColumns: string[] | null = st.all ? null : st.keyColumns;
    if (!keyColumns && !engineNo && driver?.capabilities.foreign_keys && !driver.capabilities.billed_metadata) {
      try {
        const tables = await relationsSchema(src.connectionId, src.database);
        if (seq !== cellSeq) return;
        const names = r.columns.map((c) => columnOf(c.name)).filter((n): n is string => n !== null);
        keyColumns = uniqueKey(findTable(tables, st.target), names);
      } catch {
        // No unique key known: cut values say why they aren't read.
      }
    }
    if (seq === cellSeq) cellSource.value = { ...base, table: st.target, columnOf, keyColumns, noRead: engineNo };
  },
  { immediate: true },
);

function follow(link: FkLink, row: number) {
  const src = props.editSource;
  const values = link.cols.map((c) => current.value?.rows[row]?.[c] ?? null);
  const filters = jumpFilters(link, values);
  if (!src || !filters) return;
  openFiltered(src.connectionId, src.database, link.table, filters);
}

// "Buscar similares" (docs/vectors.md): a vector cell of a table's rows
// searches its nearest rows with the driver's native query, opened in a new
// query that runs at once, so the user sees what ran.
const searchSpec = computed(() => (props.editSource ? conns.driverOf(props.editSource.connectionId)?.vector_search ?? null : null));
/** The edited connection's driver: it tells SAP ASE from SAP SQL Anywhere,
 *  which share a dialect, for the WHERE's key columns (gridEdit.comparableType). */
const editDriverId = computed(() => (props.editSource ? conns.driverOf(props.editSource.connectionId)?.id ?? '' : ''));
const similarColumns = computed(() => {
  const s = setup.value;
  if (!s || typeof s === 'string' || !current.value) return [];
  return searchableColumns(current.value.columns, searchSpec.value);
});
/** The search panel opened from a cell, with its vector. */
const searchPanel = ref<{ connectionId: string; database: string; object: ObjectRef; column: string; vector: string; filters: ColumnFilter[] } | null>(null);
async function findSimilar(row: number, col: number, panel = false) {
  const src = props.editSource;
  const s = setup.value;
  const spec = searchSpec.value;
  const r = current.value;
  if (!src || !s || typeof s === 'string' || !spec || !r) return;
  const column = r.columns[col];
  if (panel) {
    searchPanel.value = {
      connectionId: src.connectionId, database: src.database, object: s.target, column: column.name, vector: String(r.rows[row]?.[col] ?? ''),
      filters: Object.values(props.filters ?? {}).flatMap((f) => f.filters),
    };
    return;
  }
  const query = cellQuery(column, r.rows[row]?.[col]);
  if (!query) return;
  // The table's describe (cached): the index's metric, the index and the
  // columns for the request (and, read by the driver, what it needs).
  let table: TableSchema | undefined;
  try {
    table = findTable(await relationsSchema(src.connectionId, src.database), s.target);
  } catch { /* no schema: the driver's defaults */ }
  const metric = indexMetric(table, column.name, spec);
  // The row as the user knows it: its key's values, else its number.
  const keyText = s.all ? '' : s.keyColumns
    .map((k) => r.columns.findIndex((c) => c.name === k))
    .filter((i) => i >= 0)
    .map((i) => String(r.rows[row]?.[i] ?? 'NULL'))
    .join(', ');
  const label = t('vectors:search.label.similar', { row: keyText || String(row + 1) });
  try {
    // The grid's filters go with the search where the engine combines them.
    const gridFilters = Object.values(props.filters ?? {}).flatMap((f) => f.filters);
    if (gridFilters.length && !spec.filters) ElMessage.info(t('results:similar.noFilters'));
    const req = {
      ...similarRequest(column.name, query, metric, spec), ...tableHints(table, column.name),
      column_type: column.vector ?? null, server_version: conns.live[src.connectionId]?.serverVersion || null,
      filters: spec.filters ? gridFilters : [],
    };
    const script = await vectorSearchQuery(src.connectionId, s.target, req);
    rememberSearch(script, {
      connectionId: src.connectionId, database: src.database, table: s.target, column: column.name, k: req.k,
      vector: query.kind === 'dense' ? query.values : null, label,
    });
    await newQuery(src.connectionId, src.database, script.text, t('results:similar.queryName', { table: s.target.name }), true);
  } catch (e) {
    ElMessage.error(t('results:similar.failed', { error: errorMessage(e) }));
  }
}

// A vector search DBine wrote (find similar, the search panel): its result
// shows the search's statistics and the comparison with the previous one.
const searchRun = computed(() => searchOf(props.source?.sql));
const searchKeys = computed(() => {
  const s = setup.value;
  return s && typeof s !== 'string' && !s.all ? s.keyColumns : [];
});

const canEdit = computed(() => !!setup.value && typeof setup.value !== 'string');
const noEditReason = computed(() => (typeof setup.value === 'string' ? setup.value : props.editSource ? t('results:edit.lookingUpTable') : null));

// Whether the engine writes DELETEs (Drill, ksqlDB, InfluxDB with Flux or v3
// SQL don't): asked once per table with no rows, the error is the reason.
const deleteReason = ref<string | null>(null);
let deleteSeq = 0;
watch(
  () => (canEdit.value && props.editSource ? JSON.stringify([props.editSource.connectionId, (setup.value as EditSetup).target]) : ''),
  async (k) => {
    const seq = ++deleteSeq;
    deleteReason.value = null;
    const s = setup.value;
    const src = props.editSource;
    if (!k || !s || typeof s === 'string' || !src) return;
    try {
      await invoke<string>('update_script', { args: { connection_id: src.connectionId, target: s.target, changes: [], deletes: [] } });
    } catch (e) {
      if (seq === deleteSeq) deleteReason.value = errorMessage(e);
    }
  },
  { immediate: true },
);
const canDelete = computed(() => canEdit.value && !deleteReason.value);

/**
 * "Copiar como SQL INSERTs / UPDATEs" of rows with vectors: the table's
 * driver writes them, so each vector is its engine's literal (the generic
 * SQL would quote the JSON text). INSERTs where new rows can go; UPDATEs
 * where the rows can be edited and the copy has their key columns (vector
 * columns are never part of it). Null otherwise: the generic SQL goes.
 * The columns go with their types (`types`): the driver writes each value
 * as its column takes it (a `halfvec`, an int8 or bit vector…).
 */
async function copyScript(format: 'sql_insert' | 'sql_update', columns: ResultColumn[], rows: Cell[][]): Promise<string | null> {
  const src = props.editSource;
  if (!src || !rows.length) return null;
  const names = columns.map((c) => c.name);
  if (format === 'sql_insert') {
    const target = insertTarget.value;
    if (!target || insertReason.value) return null;
    return invoke<string>('insert_script', { args: { connection_id: src.connectionId, target, columns: names, rows: rowsForScripts(columns, rows), types: columns } });
  }
  const s = setup.value;
  if (!s || typeof s === 'string' || s.keyColumns.some((k) => !names.includes(k))) return null;
  const metas = columns.map(vectorMeta);
  // SET every column the WHERE leaves out (as the generic copy does).
  const changes = rows.map((row) => {
    const key = rowKey(columns, row, s, props.dialect ?? '', editDriverId.value, exactKeys);
    const inKey = new Set(key.map(([n]) => n));
    return { key, set: names.flatMap((n, i) => (inKey.has(n) ? [] : [[n, scriptValue(metas[i], row[i] ?? null)] as [string, ScriptValue]])), row: [] };
  }).filter((ch) => ch.set.length);
  if (!changes.length) return null;
  return invoke<string>('update_script', { args: { connection_id: src.connectionId, target: s.target, changes, types: columns } });
}

// -- new rows / documents (INSERT code: the driver's `insert_script`) --------------------
/** Where new rows go: the edit setup's table, or the tab's own object (an
 *  empty collection has no result columns, so no setup). */
const insertTarget = computed<ObjectRef | null>(() => {
  const s = setup.value;
  if (s && typeof s === 'object') return s.target;
  return props.editSource?.target ?? null;
});
/** Document engines add documents as JSON; a result with no columns too. */
const addsDocuments = computed(() => documentLanguage(props.editSource?.language) || !current.value);
// Whether the engine writes INSERTs (InfluxDB doesn't): asked once per
// table with no rows, the error is the reason.
const insertReason = ref<string | null>(null);
let insertSeq = 0;
watch(
  () => (insertTarget.value && props.editSource ? JSON.stringify([props.editSource.connectionId, insertTarget.value, current.value?.columns.map((c) => c.name) ?? []]) : ''),
  async (k) => {
    const seq = ++insertSeq;
    insertReason.value = null;
    const target = insertTarget.value;
    const src = props.editSource;
    if (!k || !target || !src) return;
    try {
      const types = current.value?.columns ?? [];
      const columns = types.map((c) => c.name);
      await invoke<string>('update_script', { args: { connection_id: src.connectionId, target, changes: [], inserts: [], columns, types } });
    } catch (e) {
      if (seq === insertSeq) insertReason.value = errorMessage(e);
    }
  },
  { immediate: true },
);
const canInsert = computed(() => !!insertTarget.value && !insertReason.value && !applying.value);
const grid = ref<InstanceType<typeof ResultGrid> | null>(null);
/** Totals of the cells selected in the grid (two or more). */
const stats = computed(() => (view.value === 'table' ? grid.value?.selectionStats ?? null : null));
const fmtNum = (x: number) => x.toLocaleString(locale(), { maximumFractionDigits: 4 });
const statsText = computed(() => {
  const s = stats.value;
  if (!s) return '';
  const parts = [t('results:grid.stats.count', { n: fmtNum(s.count) })];
  if (s.numbers) parts.push(t('results:grid.stats.sum', { v: fmtNum(s.sum) }), t('results:grid.stats.avg', { v: fmtNum(s.avg) }), t('results:grid.stats.min', { v: fmtNum(s.min) }), t('results:grid.stats.max', { v: fmtNum(s.max) }));
  return parts.join(' · ');
});
const statsTitle = computed(() => (stats.value ? t('results:grid.stats.title', { cells: fmtNum(stats.value.cells), numbers: fmtNum(stats.value.numbers) }) : ''));
const docOpen = ref(false);
/** "Agregar fila": a blank row at the end of the grid, its first cell in
 *  edit; document engines (and results with no columns) open the JSON editor. */
function addRow() {
  if (!canInsert.value) {
    if (insertReason.value) ElMessage.info({ message: t('results:insert.cant', { reason: insertReason.value }), duration: 3500 });
    return;
  }
  if (addsDocuments.value || typeof active.value !== 'number' || !current.value) { docOpen.value = true; return; }
  const list = (added[active.value] ??= []);
  list.push({});
  const r = current.value.rows.length + list.length - 1;
  nextTick(() => grid.value?.editRow(toView(r)));
}
function addDocuments(list: Record<string, unknown>[]) {
  docs.value = [...docs.value, ...list];
  docOpen.value = false;
}
const noDeleteReason = computed(() => deleteReason.value ?? noEditReason.value);
/** The edits bar's note: no primary key, and the columns left out of the WHERE. */
const editNote = computed(() => {
  const s = setup.value;
  const r = current.value;
  if (!s || typeof s === 'string' || !r) return null;
  const skipped = skippedKeyColumns(r.columns, s, props.dialect ?? '', editDriverId.value);
  // Vector columns are said apart: they aren't binary or large values.
  const isVec = (n: string) => !!vectorMeta(r.columns.find((c) => c.name === n));
  const others = skipped.filter((n) => !isVec(n));
  const vectors = skipped.filter(isVec);
  const parts = [
    s.note,
    others.length ? t('core:gridEdit.skippedColumns', { columns: others.join(', ') }) : null,
    vectors.length ? t('vectors:edit.skippedColumns', { columns: vectors.join(', ') }) : null,
  ].filter(Boolean);
  return parts.length ? parts.join(' ') : null;
});

function onDelete(rows: number[], mark: boolean) {
  // Locked while a save runs: what it sends is fixed, and its rows go when it ends.
  if (typeof active.value !== 'number' || applying.value) return;
  // New rows are dropped (from the last, so the indexes hold).
  const base = current.value?.rows.length ?? 0;
  const fresh = rows.filter((r) => r >= base).sort((a, b) => b - a);
  if (fresh.length) {
    const list = added[active.value] ?? [];
    for (const r of fresh) list.splice(r - base, 1);
    rows = rows.filter((r) => r < base);
    if (!rows.length) return;
  }
  const cur = deletes[active.value] ?? new Set<number>();
  const next = new Set(cur);
  for (const r of rows) {
    if (mark) next.add(r);
    else next.delete(r);
  }
  if (next.size) deletes[active.value] = next;
  else delete deletes[active.value];
}

/** Columns the grid doesn't edit: Oracle's SDO_GEOMETRY, which the driver
 *  sends as EWKT text for the map (writing that text back would fail). */
const readOnlyColumns = computed<Record<number, string>>(() => {
  const out: Record<number, string> = {};
  current.value?.columns.forEach((c, i) => {
    if (/^sdo_geometry$/i.test(c.type_name)) out[i] = t('results:edit.convertedSpatial', { column: c.name });
  });
  return out;
});

/** `bytes`: the value is bytes the user gave as such (a file loaded into the
 *  cell); any other edit of the cell clears that. */
function onEdit(r: number, c: number, value: Cell | undefined, bytes = false) {
  if (typeof active.value !== 'number' || applying.value) return;
  if (value !== undefined && readOnlyColumns.value[c]) return;
  const base = current.value?.rows.length ?? 0;
  if (r >= base) {
    const cells = added[active.value]?.[r - base];
    if (!cells) return;
    if (value === undefined) delete cells[c];
    else cells[c] = value;
    markBytes(cells, c, bytes && value !== undefined);
    return;
  }
  const set = (edits[active.value] ??= {});
  if (value === undefined) {
    if (set[r]) {
      delete set[r][c];
      markBytes(set[r], c, false);
      if (!Object.keys(set[r]).length) delete set[r];
    }
  } else {
    (set[r] ??= {})[c] = value;
    markBytes(set[r], c, bytes);
  }
}
function discard() {
  if (typeof active.value !== 'number' || applying.value) return;
  delete edits[active.value];
  delete deletes[active.value];
  delete added[active.value];
  docs.value = [];
}

// The code, regenerated as the edits change. Not shown in the bar (it grows
// with every edit): "Guardar" shows it in full before running.
const code = ref('');
const codeError = ref<string | null>(null);
let codeTimer: ReturnType<typeof setTimeout> | undefined;
watch(
  () => [currentEdits.value, currentDeletes.value, currentAdded.value, docs.value, setup.value] as const,
  () => {
    clearTimeout(codeTimer);
    codeTimer = setTimeout(generate, 150);
  },
  { deep: true },
);
/** Document engines get nested fields as objects, not their JSON text: the
 *  driver sends them as text for the grid, and an edit (here or in the JSON
 *  tree) writes the field back the same way. Only fields that are objects or
 *  arrays (by their type, or their value when the engine gives no type). */
function asDocValue(col: ResultColumn | undefined, v: unknown): unknown {
  if (!documents.value || typeof v !== 'string') return v;
  const t = v.trim();
  if (!((t.startsWith('{') && t.endsWith('}')) || (t.startsWith('[') && t.endsWith(']')))) return v;
  const ty = (col?.type_name ?? '').toLowerCase();
  if (ty && !/object|array|document|nested|map|list|json/.test(ty)) return v;
  try { return JSON.parse(t); } catch { return v; }
}
function asDocPairs(columns: ResultColumn[], pairs: [string, unknown][]): [string, unknown][] {
  if (!documents.value) return pairs;
  const byName = new Map(columns.map((c) => [c.name, c]));
  return pairs.map(([k, v]) => [k, asDocValue(byName.get(k), v)]);
}
async function generate() {
  const s = setup.value;
  const r = current.value;
  const src = props.editSource;
  const target = insertTarget.value;
  if (!pending.value || !src || !target) { code.value = ''; codeError.value = null; return; }
  const dialect = props.dialect ?? '';
  try {
    const editable = !!s && typeof s === 'object' && !!r;
    const changes = (editable ? buildChanges(r.columns, r.rows, currentEdits.value, s, dialect, currentDeletes.value, editDriverId.value, bytesOf, exactKeys) : [])
      .map((ch) => ({ ...ch, set: asDocPairs(r!.columns, ch.set), row: asDocPairs(r!.columns, ch.row) }));
    // In row order, so the script reads like the grid.
    const keys = editable ? [...currentDeletes.value].sort((a, b) => a - b).map((i) => rowKey(r.columns, r.rows[i], s, dialect, editDriverId.value, exactKeys)) : [];
    const inserts = [...(r ? buildInserts(r.columns, currentAdded.value).map((row) => asDocPairs(r.columns, row)) : []), ...docs.value.map((d) => Object.entries(d))];
    // The new rows' bytes, row by row (the typed documents have none).
    const insertBytes = r ? buildInsertBytes(r.columns, currentAdded.value, bytesOf) : [];
    if (!changes.length && !keys.length && !inserts.length) { code.value = ''; codeError.value = null; return; }
    // Without deletes / inserts the call stays as before (older behavior, same code).
    // The result's columns go with their types: the driver writes each value
    // as its column takes it.
    const args = {
      connection_id: src.connectionId, target, changes,
      ...(keys.length ? { deletes: keys } : {}),
      ...(inserts.length ? { inserts, identity: editable ? s.identity : [] } : {}),
      ...(insertBytes.some((b) => b.length) ? { insert_binary: insertBytes } : {}),
      ...(r ? { types: r.columns } : {}),
    };
    code.value = await invoke<string>('update_script', { args });
    codeError.value = null;
  } catch (e) {
    code.value = '';
    codeError.value = errorMessage(e);
  }
}
/** "2 celdas modificadas en 1 fila y 3 filas para eliminar": what's pending.
 *  Each part is a whole phrase (its two counts in one message), joined as a list. */
function pendingText(key: 'summary' | 'hint') {
  const parts = [
    editCount.value ? t('results:edit.changed', { count: editCount.value, rows: editRows.value }) : null,
    deleteCount.value ? t('results:edit.deletes', { count: deleteCount.value }) : null,
    currentAdded.value.length ? t('results:edit.newRows', { count: currentAdded.value.length }) : null,
    docs.value.length ? t(documentLanguage(props.editSource?.language) ? 'results:edit.newDocs' : 'results:edit.newRows', { count: docs.value.length }) : null,
  ].filter((p): p is string => !!p);
  const list = listOf(parts);
  if (key === 'summary') return t('results:edit.pending', { list });
  // The hint explains the order the statements run in when there's more than one kind.
  if (newCount.value) return t('applyEdits:hintInserts', { list });
  return editCount.value && deleteCount.value ? t('applyEdits:hintBoth', { list }) : t('applyEdits:hint', { list });
}
const summary = computed(() => pendingText('summary'));
const applyHint = computed(() => pendingText('hint'));
function addToQuery() {
  if (!code.value || applying.value) return;
  emit('script', code.value);
  discard();
}
// "Guardar": the code in a dialog to review (and copy), then run on its
// own session. Nothing runs without that click. The run is a task
// (stores/tasks.ts): "Seguir en segundo plano" closes the dialog and the
// save goes on, also if the tab closes; "Guardando…" in the edits bar or
// "Ver detalle" opens the dialog again while it runs. The grid is locked
// meanwhile (no edit can be made that the save would then drop). Once it
// ends, "Ver detalle" shows the task's own detail (its SQL and outcome).
const applyOpen = ref(false);
const applying = ref(false);
const applyError = ref<string | null>(null);
/** The code being run (the edits may change meanwhile). */
const applyingCode = ref('');
let applyTask: TaskHandle | null = null;
const applyTaskId = ref<string | null>(null);
const tasks = useTasksStore();
const applyCancelling = computed(() => !!(applying.value && applyTaskId.value && tasks.byId(applyTaskId.value)?.cancelling));
/** The dialog's "Cancelar": closes it, or stops the save while it runs. */
function cancelApply() {
  if (applying.value && applyTaskId.value) tasks.cancel(applyTaskId.value);
  else applyOpen.value = false;
}
let alive = true;
onBeforeUnmount(() => {
  alive = false;
  // The tab closed mid-save: it goes on, says so when it ends, and its
  // detail is the task's own (this dialog is gone).
  if (applying.value && applyTask) {
    applyTask.setReopen(undefined);
    applyTask.background();
  }
});
/** A cell still being edited commits (its input commits on blur) and the
 *  code is generated now instead of after the debounce, so a save takes it. */
async function flushEdits() {
  const el = document.activeElement;
  if (el instanceof HTMLElement && root.value?.contains(el)) el.blur();
  await nextTick();
  clearTimeout(codeTimer);
  await generate();
}
async function reviewApply() {
  // Mid-save it shows the run (sent to the background or not).
  if (applying.value) { applyOpen.value = true; return; }
  await flushEdits();
  if (!code.value || applying.value) return;
  applyError.value = null;
  applyOpen.value = true;
  void loadImpact();
}
// -- what a delete takes with it (composables/deletePreview, docs/delete-preview.md) ------
// With rows marked for deletion on an engine that enforces its foreign keys,
// the dialog asks `delete_preview` (read-only counts on a session of its
// own) what the keys pointing at them will do, before anything runs.
const impact = ref<DeletePreview | null>(null);
const impactLoading = ref(false);
const impactError = ref<string | null>(null);
let impactId: string | null = null;
const impactShown = computed(() => impactLoading.value || !!impactError.value || showsImpact(impact.value));
const impactList = computed(() => (impact.value ? impactRows(impact.value.items) : []));
/** Stops a preview still counting (the dialog closed, or a new one started). */
function stopImpact() {
  if (impactId) void invoke('cancel_query', { args: { session_id: `delete-preview:${impactId}` } }).catch(() => {});
  impactId = null;
  impactLoading.value = false;
}
async function loadImpact() {
  stopImpact();
  impact.value = null;
  impactError.value = null;
  const src = props.editSource;
  const r = current.value;
  const s = setup.value;
  if (!src || !r || !s || typeof s !== 'object' || !currentDeletes.value.size) return;
  if (!conns.driverOf(src.connectionId)?.capabilities.enforced_foreign_keys) return;
  let keys;
  try {
    keys = [...currentDeletes.value].sort((a, b) => a - b).map((i) => rowKey(r.columns, r.rows[i], s, props.dialect ?? '', editDriverId.value, exactKeys));
  } catch {
    return;
  }
  const id = `${Date.now()}:${Math.random().toString(36).slice(2)}`;
  impactId = id;
  impactLoading.value = true;
  try {
    // The FK jump's copy of the keys, when it has one (no second catalog read).
    const tables = await relationsSchema(src.connectionId, src.database).catch(() => null);
    if (id !== impactId) return;
    const p = await invoke<DeletePreview>('delete_preview', {
      args: { preview_id: id, connection_id: src.connectionId, database: src.database, target: s.target, keys, types: r.columns, ...(tables ? { tables } : {}) },
    });
    if (id === impactId) impact.value = p;
  } catch (e) {
    if (id === impactId) impactError.value = tb(errorMessage(e));
  } finally {
    if (id === impactId) {
      impactId = null;
      impactLoading.value = false;
    }
  }
}
watch(applyOpen, (open) => { if (!open) stopImpact(); });
onBeforeUnmount(stopImpact);
/** The child rows a first-level key reaches, as the other table's filters. */
function impactFilters(node: ImpactNode): Record<string, FilterState> | null {
  const r = current.value;
  if (!r || !links.value) return null;
  const rows = [...currentDeletes.value].sort((a, b) => a - b).map((i) => r.rows[i]);
  const filters = childFilters(node, links.value.children, rows);
  if (!filters) return null;
  const out: Record<string, FilterState> = {};
  for (const f of filters) out[f.column] = { text: describeFilter(f), filters: [f] };
  return out;
}
/** "Ver filas": the child table's data filtered to them (the edits stay pending). */
function openImpact(node: ImpactNode) {
  const src = props.editSource;
  const filters = impactFilters(node);
  if (!src || !filters) return;
  applyOpen.value = false;
  void openFiltered(src.connectionId, src.database, node.table, filters);
}
function applyInBackground() {
  applyTask?.background();
  applyOpen.value = false;
}
let applyStarting = false;
async function applyEdits() {
  if (applying.value || applyStarting) return;
  applyStarting = true;
  try { await flushEdits(); } finally { applyStarting = false; }
  const src = props.editSource;
  const r = current.value;
  const at = active.value;
  if (!src || !code.value || applying.value) return;
  applying.value = true;
  applyError.value = null;
  const sql = applyingCode.value = code.value;
  // What's saved, as it is now: the grid takes it only if it still shows these rows.
  const outcome = props.outcome;
  const edited = liveEdits.value.map(([row, cols]) => [row, { ...cols }] as const);
  const gone = [...currentDeletes.value].sort((a, b) => b - a);
  const fresh = currentAdded.value.map((cells) => ({ ...cells }));
  const inserted = fresh.length + docs.value.length;
  const target = setup.value && typeof setup.value === 'object' ? setup.value.target : null;
  const where = target ? (target.schema ? `${target.schema}.${target.name}` : target.name) : (props.title || src.database);
  const sessionId = `apply:${Date.now()}:${Math.random().toString(36).slice(2)}`;
  const task = applyTask = startTask({
    kind: 'apply-edits',
    title: t('tasks:dialogs.applyEdits', { table: where }),
    connectionId: src.connectionId, database: src.database,
    cancel: () => api.cancelQuery(sessionId),
    reopen: () => { if (alive) applyOpen.value = true; },
  });
  applyTaskId.value = task.id;
  task.log(sql);
  try {
    const o = await api.executeQuery({ sessionId, connectionId: src.connectionId, database: src.database, sql, maxRows: 10, record: true });
    if (o.error) {
      applyError.value = tb(o.error);
      if (task.isCancelling) task.cancelled(); else task.fail(applyError.value);
      return;
    }
    const affected = o.results.reduce((n, x) => n + (x.rows_affected ?? 0), 0);
    const done = !affected ? t('applyEdits:done') : gone.length || inserted ? t('applyEdits:doneAffected', { count: affected }) : t('applyEdits:doneRows', { count: affected });
    task.finish(undefined, done);
    if (!alive) return;
    // The grid shows the saved values right away (a table's data also
    // reloads): edited cells take their values, deleted rows go.
    // New rows join the grid with the values set (a default the server
    // filled in shows when the table's data reloads).
    if (props.outcome === outcome && r && typeof at === 'number') {
      for (const [row, cols] of edited) {
        for (const [col, value] of Object.entries(cols)) r.rows[Number(row)][Number(col)] = value as Cell;
      }
      for (const i of gone) r.rows.splice(i, 1);
      for (const cells of fresh) r.rows.push(r.columns.map((_, c) => (c in cells ? cells[c] : null)));
      r.total_rows = Math.max(0, r.total_rows - gone.length + fresh.length);
      delete edits[at];
      delete deletes[at];
      delete added[at];
    }
    if (props.outcome === outcome) docs.value = [];
    const shown = applyOpen.value;
    applyOpen.value = false;
    if (shown) ElMessage.success(done);
    emit('applied');
  } catch (e) {
    applyError.value = errorMessage(e);
    if (task.isCancelling) task.cancelled(); else task.fail(e);
  } finally {
    applying.value = false;
    applyTask = null;
    applyTaskId.value = null;
    // The dialog now shows the grid's next edits, not this run.
    task.setReopen(undefined);
    api.closeSession(sessionId).catch(() => {});
  }
}
/** Mid-save, the SQL that's running; otherwise the pending edits' code. */
async function copyCode() {
  const text = applying.value ? applyingCode.value : code.value;
  try { await navigator.clipboard.writeText(text); ElMessage.success({ message: t('results:edit.codeCopied'), duration: 1200 }); } catch { /* ignore */ }
}

// -- export ---------------------------------------------------------------------------------
const exporting = ref<{ format: ExportFormat } | null>(null);
/** The source an export runs again (a connection's query). */
const runSource = computed(() => (props.source?.notebookTab ? null : props.source ?? null));
/** What "Exportar todo" runs again: a connection's query, or a DataFrame SQL
 *  cell's SQL on its tab's DuckDB session (over the DataFrames its run read). */
const exportSource = computed<ExportSource | null>(() => {
  if (typeof active.value !== 'number') return null;
  // A run on several databases: the script runs again on the result's databases.
  if (props.multiExport) {
    const multi = props.multiExport.sets[active.value];
    return multi ? { connectionId: props.multiExport.connectionId, database: '', sql: props.multiExport.sql, resultIndex: 0, multi } : null;
  }
  if (!props.source) return null;
  // Only some of the script's results here: the result's own statement runs.
  const o = own.value;
  return o ? { ...props.source, sql: o.sql, resultIndex: o.index } : { ...props.source, resultIndex: active.value };
});
/** What the chart's whole result reads: the result's own statement when known. */
const chartSource = computed(() => (props.source && own.value ? { ...props.source, sql: own.value.sql } : props.source ?? null));
/** A DataFrame SQL cell's result cut for display: its charts start over the
 *  whole result (DuckDB aggregates it locally, no server is involved). */
const chartWholeByDefault = computed(() => wholeChartByDefault(chartSource.value, current.value));

/** Quick export: the rows already loaded, straight to a file. */
async function quickExport(format: ExportFormat) {
  const r = current.value;
  if (!r) return;
  const fmt = EXPORT_FORMATS.find((f) => f.id === format)!;
  let path: string | null = null;
  try {
    path = await save({ defaultPath: fileName(props.title ?? t('results:defaultFileName'), format), filters: [{ name: fmt.filter, extensions: [fmt.ext] }] });
  } catch { /* outside Tauri */ }
  if (!path) return;
  const options = defaultOptions(format, props.title ?? t('results:defaultTableName'), props.dialect ?? '');
  // A result cut for display exports every row: its query runs again and
  // streams to the file (as the advanced export's "all" does).
  const all = r.truncated ? exportSource.value : null;
  if (all) return quickExportAll(path, options, all, r.total_rows);
  try {
    const res = await exportApi.rows(path, options, r.columns, r.rows, runSource.value?.connectionId ?? props.editSource?.connectionId);
    ElMessage.success({
      message: r.truncated
        ? t('results:export.doneLoaded', { count: res.rows, rows: res.rows.toLocaleString(locale()) })
        : t('results:export.done', { count: res.rows, rows: res.rows.toLocaleString(locale()) }),
      duration: r.truncated ? 5000 : 2500,
    });
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

/** Quick export of a cut result: the whole result, streamed, as a task. */
async function quickExportAll(path: string, options: ReturnType<typeof defaultOptions>, all: NonNullable<typeof exportSource.value>, totalRows?: number | null) {
  const exportId = crypto.randomUUID();
  const h = startTask({
    kind: 'export',
    title: t('tasks:genImportExport.export', { file: path.split(/[\\/]/).pop() ?? path }),
    connectionId: all.connectionId || undefined,
    database: all.notebookTab ? undefined : all.database,
    cancel: () => exportApi.cancel(exportId),
  });
  try {
    let done = 0;
    // A DataFrame SQL cell's run, or a run on several databases, counted every row.
    const known = (all.notebookTab || all.multi) && totalRows ? totalRows : undefined;
    await h.listen<{ id: string; rows: number; total?: number }>('export-progress', (e) => {
      if (e.payload.id !== exportId) return;
      done = Math.max(done, e.payload.rows);
      const total = e.payload.total ?? known;
      h.progress({ done, total: total != null && done <= total ? total : undefined, unit: 'rows' });
    });
    const res = await exportApi.query({ exportId, ...all, path, options });
    h.finish(res, t('tasks:dialogs.rows', { count: res.rows, n: res.rows.toLocaleString(locale()) }));
    ElMessage.success({ message: t('results:export.done', { count: res.rows, rows: res.rows.toLocaleString(locale()) }), duration: 2500 });
  } catch (e) {
    if (h.isCancelling) h.cancelled(); else { h.fail(e); ElMessage.error(errorMessage(e)); }
  }
}

function onExportCommand(cmd: string) {
  if (cmd === 'advanced') exporting.value = { format: 'csv' };
  // Only the search's rows show: the dialog asks which rows go.
  else if (searchFound.value) exporting.value = { format: cmd as ExportFormat };
  else quickExport(cmd as ExportFormat);
}

// ⌘E (the registry's `results.export`) opens the advanced export, when this
// pane is the visible one.
const root = ref<HTMLDivElement | null>(null);
function onKey(e: KeyboardEvent) {
  if (isSaveShortcut(e)) saveShortcut(e);
}
const unregisterExport = registerCommand('results.export', () => { exporting.value = { format: 'csv' }; }, () => !!current.value && inFocusedEditor(root.value));
onMounted(() => window.addEventListener('keydown', onKey));
onBeforeUnmount(() => { window.removeEventListener('keydown', onKey); unregisterExport(); });

// -- replace (the Replace row of the search bar: composables/gridReplace.ts) --------------------
// Each replacement becomes a pending edit, exactly like a typed one: the
// grid marks it, "Deshacer cambio" and "Descartar" undo it and only
// "Guardar" (with its review) writes it. Nothing is written here.
// "Reemplazar todo" covers the whole result: a result cut at "Filas máx."
// is read whole again first (read only, composables/wholeResult.ts).
type Blocks = { from: number; to: number; cols: number[] }[];
const rep = reactive({
  open: false,
  text: '',
  scope: 'all' as ReplaceScope,
  /** "La columna actual": the column, taken when the scope is chosen. */
  column: null as number | null,
  /** "Las celdas elegidas": the selection, taken when the scope is chosen. */
  cells: null as { areas: Area[]; size: number; toView: (row: number) => number } | null,
  status: '',
  error: false,
  /** A replace or a read going on: what the bar says, and how to stop it. */
  busy: null as { label: string; cancel: (() => void) | null } | null,
  /** The last "Reemplazar todo", to undo it as a whole. */
  undo: null as { result: number; entries: UndoEntry[] } | null,
});
watch(() => props.outcome, () => {
  rep.undo = null;
  rep.status = '';
  rep.cells = null;
  rep.column = null;
  if (rep.scope !== 'all') rep.scope = 'all';
});
watch(active, () => { rep.undo = null; rep.status = ''; });
watch(pending, (p) => { if (!p) rep.undo = null; });
const replaceKey = computed(() => bindingLabel('results.replace'));
/** Why this result's cells can't be replaced (the same rules as typing in them). */
const replaceReason = computed<string | null>(() => {
  if (applying.value) return t('results:replace.saving');
  if (canEdit.value) return null;
  return noEditReason.value ?? t('results:replace.readOnly');
});
const scopeColumnName = computed(() => (rep.column !== null ? current.value?.columns[rep.column]?.name ?? '' : ''));

function openReplace() {
  if (!current.value || view.value !== 'table') return;
  const fresh = !finder.open || !finder.text;
  finder.show();
  rep.open = true;
  // A block of cells selected: the replace starts in it.
  const blocks = grid.value?.selectedBlocks() ?? null;
  if (blocks) chooseScope('selection', blocks);
  nextTick(() => (fresh ? searchBar.value?.focus() : searchBar.value?.focusReplace()));
}
function toggleReplace() {
  if (rep.open) rep.open = false;
  else openReplace();
}
const unregisterReplace = registerCommand('results.replace', openReplace, () => !!current.value && view.value === 'table' && !!root.value?.contains(document.activeElement));
onBeforeUnmount(() => { unregisterReplace(); rep.busy?.cancel?.(); });

/** The scope, and what it means taken now: the active cell's column, or the
 *  grid's selection (its rows as the result's, through "Solo filas"). */
function chooseScope(scope: ReplaceScope, given?: Blocks | null) {
  rep.scope = scope;
  rep.status = '';
  rep.error = false;
  if (scope === 'column') {
    const a = grid.value?.activeCell();
    rep.column = a ? a.c : finder.scope ?? finder.at?.c ?? null;
  } else if (scope === 'selection') {
    let blocks = given ?? grid.value?.selectedBlocks() ?? null;
    const a = grid.value?.activeCell();
    if (!blocks && a) blocks = [{ from: a.r, to: a.r, cols: [a.c] }];
    const v = searchView.value;
    const rowAt = v ? (p: number) => v[p] ?? -1 : undefined;
    const areas = (blocks ?? []).map((b) => ({ ...b, rowAt }));
    rep.cells = blocks ? markRaw({ areas, size: areaSize(areas), toView: (row: number) => placeIn(v, row) }) : null;
  }
}
/** The match at result row `row`, column `c` is one the scope covers. */
function inScope(row: number, c: number): boolean {
  if (rep.scope === 'column') return c === rep.column;
  if (rep.scope === 'selection') {
    const s = rep.cells;
    if (!s) return false;
    const p = s.toView(row);
    return p >= 0 && s.areas.some((a) => p >= a.from && p <= a.to && a.cols.includes(c));
  }
  return true;
}
/** The scope's cells in a result of `rows` rows. */
function scopeAreas(rows: number): Area[] | null {
  const cols = finder.searched;
  if (rep.scope === 'all') return rows ? [{ from: 0, to: rows - 1, cols }] : [];
  if (rep.scope === 'column') return rep.column === null ? null : rows && cols.includes(rep.column) ? [{ from: 0, to: rows - 1, cols: [rep.column] }] : [];
  return rep.cells?.areas ?? null;
}

function replacePass(areas: Area[]): ReplacePass | null {
  const r = current.value;
  const i = active.value;
  const re = finder.re;
  if (!r || typeof i !== 'number' || !re) return null;
  const known = hints.value;
  const plans = r.columns.map((col, c) => {
    const h = known?.[c];
    const values = h?.kind === 'enum' ? h.values : null;
    return columnPlan(col, { readOnly: !!readOnlyColumns.value[c], values, multi: h?.kind === 'enum' && h.multi });
  });
  const raw = toRaw(edits[i] ?? {}) as Edits;
  return {
    rows: r.rows, edits: raw, deleted: currentDeletes.value, plans, types: r.columns.map((c) => c.type_name),
    replacer: replacer(re, rep.text, finder.regex), areas,
    isBytes: (row, c) => !!raw[row] && !!bytesCells.get(raw[row])?.has(c),
  };
}
/** The replacements as the current result's pending edits; how to undo them. */
function writeChanges(changes: Change[]): UndoEntry[] {
  const i = active.value as number;
  const r = current.value!;
  const next: Edits = { ...(toRaw(edits[i] ?? {}) as Edits) };
  const undo = applyChanges(next, r.rows, changes);
  // A replaced cell holds text now, not the bytes of a file loaded into it.
  for (const ch of changes) { const row = next[ch.r]; if (row) bytesCells.get(row)?.delete(ch.c); }
  if (Object.keys(next).length) edits[i] = next;
  else delete edits[i];
  return undo;
}

const reasonText = (why: SkipReason, n = 1) => t(`results:replace.reason.${why}`, { count: n, n: n.toLocaleString(locale()) });
/** "12 sin cambiar: 10 no son texto y 2 son NULL", or ''. */
function skippedText(tally: ReplaceTally): string {
  const parts = SKIP_REASONS.flatMap((why) => (tally.skipped[why] ? [reasonText(why, tally.skipped[why])] : []));
  if (!parts.length) return '';
  const n = Object.values(tally.skipped).reduce((a, b) => a + (b ?? 0), 0);
  return t('results:replace.skipped', { count: n, n: n.toLocaleString(locale()), list: listOf(parts) });
}
function say(text: string, error = false) {
  rep.status = text;
  rep.error = error;
}

/** Reveals the next match the scope covers from `first` (going on with
 *  the search's next ones); null when there's none. */
function nextInScope(first: Spot | null): Spot | null {
  let s = first;
  for (let n = 0; s && n <= finder.total; n++) {
    if (inScope(finder.rowOf(s), s.c)) {
      const p = toView(finder.rowOf(s));
      if (p >= 0) grid.value?.goTo(p, s.c);
      return s;
    }
    s = finder.go(1);
  }
  return null;
}

/** "Reemplazar": the match the search is on, then on to the next one. With
 *  none (or one outside the scope), it goes to the next one first. */
async function replaceOne() {
  if (replaceReason.value || rep.busy || !finder.re) return;
  if (finder.busy || finder.needle !== finder.text) { finder.afterSearch(() => { void replaceOne(); }); return; }
  const s = finder.at;
  if (!s || !inScope(finder.rowOf(s), s.c)) {
    if (!nextInScope(finder.go(1))) say(finder.total ? t('results:replace.noneInScope') : t('results:tree.noMatches'));
    return;
  }
  const row = finder.rowOf(s);
  await ensureHints();
  const pass = replacePass([{ from: row, to: row, cols: [s.c] }]);
  const res = pass && (await runReplace(pass, { collect: true }));
  if (!res) return;
  const why = SKIP_REASONS.find((x) => res.tally.skipped[x]);
  say(why ? t('results:replace.cellSkipped', { reason: t(`results:replace.why.${why}`) }) : '');
  if (res.changes.length) writeChanges(res.changes);
  // On to the next match once the search sees the new value.
  finder.goAfter(row, s.c, (next) => {
    if (!nextInScope(next) && !why) say(t('results:replace.noMore'));
  });
}

/** Can a cut result be read whole again here (its query, one database)? */
const canReadWhole = computed(() => !!props.source && !props.source.notebookTab && !props.multiExport && !!exportSource.value);
/** Reads the current result whole, after asking; false when it didn't. */
async function loadWhole(): Promise<boolean> {
  const o = props.outcome;
  const r = current.value;
  const i = active.value;
  const src = props.source;
  const from = exportSource.value;
  if (!o || !r || typeof i !== 'number') return false;
  const shown = r.rows.length.toLocaleString(locale());
  if (!canReadWhole.value || !src || !from) {
    say(t('results:replace.cutCantRead', { shown }), true);
    return false;
  }
  try {
    await confirmBox(t('results:replace.cutConfirm', { shown, total: totalText(r) }), t('results:replace.all'), {
      confirmButtonText: t('results:replace.readAll'), cancelButtonText: t('common:cancel'), type: 'info',
    });
  } catch { return false; }
  const sqlOf = (k: number) => props.resultSql?.[k] ?? src.sql;
  const set = o.results.slice(0, i).filter((x, k) => x.statement === r.statement && sqlOf(k) === sqlOf(i)).length;
  const readId = crypto.randomUUID();
  let stopped = false;
  rep.busy = { label: t('results:replace.reading'), cancel: () => { stopped = true; void cancelWholeRead(readId).catch(() => {}); } };
  try {
    const whole = await readWholeResult(
      { readId, connectionId: from.connectionId, database: from.database, sql: from.sql, statement: r.statement ?? null, set, resultIndex: from.resultIndex },
      (n) => { if (rep.busy) rep.busy.label = t('results:replace.readingRows', { count: n, rows: n.toLocaleString(locale()) }); },
    );
    if (!whole || stopped || props.outcome !== o || active.value !== i) return false;
    adoptWhole(i, r, whole);
    return true;
  } catch (e) {
    say(t('results:replace.readFailed', { error: errorMessage(e) }), true);
    return false;
  } finally {
    rep.busy = null;
  }
}
/** The whole result takes the cut one's place in the grid (as if "Filas
 *  máx." had been "Todas"): its pending edits and deletions follow their
 *  rows by key, a local sort is applied again. */
function adoptWhole(i: number, r: StatementResult, whole: StatementResult) {
  takeRowKeys(whole);
  let rows = props.localRows ? props.localRows(r.columns, whole.rows) : whole.rows;
  const keys = localSort[i];
  if (keys?.length) {
    const sorted = sortRows(rows, r.columns, keys);
    arrived.moved(rows, sorted);
    rows = sorted;
  }
  const s = setup.value as EditSetup;
  const dialect = props.dialect ?? '';
  const keyOf = (row: Cell[]) => JSON.stringify(rowKey(r.columns, row, s, dialect, editDriverId.value, exactKeys));
  const marked = [...new Set([...Object.keys(edits[i] ?? {}).map(Number), ...(deletes[i] ?? [])])];
  const to = remapRows(r.rows, rows, marked, keyOf);
  const lost = marked.filter((k) => !to.has(k)).length;
  if (edits[i]) {
    const moved = Object.entries(toRaw(edits[i])).flatMap(([k, v]) => (to.has(Number(k)) ? [[to.get(Number(k))!, v] as const] : []));
    edits[i] = Object.fromEntries(moved);
  }
  if (deletes[i]) deletes[i] = new Set([...deletes[i]].flatMap((k) => (to.has(k) ? [to.get(k)!] : [])));
  r.rows = rows;
  r.truncated = false;
  r.total_rows = rows.length;
  r.total_exact = true;
  forget(i);
  rep.undo = null;
  sortTick.value++;
  if (lost) ElMessage.warning({ message: t('results:replace.lost', { count: lost }), duration: 5000 });
}

/** "Reemplazar todo": counts first (and says what it skips and why), then,
 *  confirmed, every replacement becomes a pending edit. */
async function replaceAll() {
  if (replaceReason.value || rep.busy || !finder.re) return;
  say('');
  let r = current.value;
  const i = active.value;
  if (!r || typeof i !== 'number') return;
  if (r.truncated && rep.scope !== 'selection') {
    if (!(await loadWhole())) return;
    r = current.value;
    if (!r) return;
  }
  await ensureHints();
  const areas = scopeAreas(r.rows.length);
  const pass = areas && replacePass(areas);
  if (!pass) { say(t('results:replace.noScope'), true); return; }
  let stopped = false;
  const fmt = (x: number) => x.toLocaleString(locale(), { style: 'percent' });
  rep.busy = { label: t('results:replace.counting', { percent: fmt(0) }), cancel: () => { stopped = true; } };
  const res = await runReplace(pass, {
    collect: true,
    cancelled: () => stopped || current.value !== r,
    onProgress: (done, total) => { if (rep.busy) rep.busy.label = t('results:replace.counting', { percent: fmt(total ? done / total : 1) }); },
  });
  rep.busy = null;
  if (!res) return;
  const { tally, changes } = res;
  const skipped = skippedText(tally);
  if (!changes.length) { say([t('results:replace.noChanges'), skipped].filter(Boolean).join(' · ')); return; }
  const fmtN = (x: number) => x.toLocaleString(locale());
  try {
    await confirmBox(
      [t('results:replace.confirm', { count: tally.changed, n: fmtN(tally.changed), rows: tally.rows, r: fmtN(tally.rows) }), skipped].filter(Boolean).join('\n'),
      t('results:replace.all'),
      { confirmButtonText: t('results:replace.all'), cancelButtonText: t('common:cancel') },
    );
  } catch { return; }
  if (current.value !== r || active.value !== i || replaceReason.value) return;
  const undo = writeChanges(changes);
  rep.undo = { result: i, entries: undo };
  say([t('results:replace.done', { count: tally.changed, n: fmtN(tally.changed), rows: tally.rows, r: fmtN(tally.rows) }), skipped].filter(Boolean).join(' · '));
}
/** Undoes the last "Reemplazar todo" (cells edited since keep their edit). */
function undoReplace() {
  const u = rep.undo;
  if (!u || active.value !== u.result || applying.value) return;
  const next: Edits = { ...(toRaw(edits[u.result] ?? {}) as Edits) };
  undoChanges(next, u.entries);
  if (Object.keys(next).length) edits[u.result] = next;
  else delete edits[u.result];
  rep.undo = null;
  say(t('results:replace.undone'));
}

// ⌘S (Ctrl+S on Windows / Linux) is "Guardar": the review dialog, when this
// pane is the visible one and its grid has pending edits. Inside the SQL
// editor ⌘S saves the query (CodeEditor), and with a dialog open (the
// review included) it does nothing: running is always the "Ejecutar" click.
async function saveShortcut(e: KeyboardEvent) {
  if (inCodeEditor(e)) return;
  e.preventDefault();
  if (applyOpen.value || modalOpen() || view.value === 'chart' || view.value === 'pivot' || view.value === 'map' || !current.value || !inFocusedEditor(root.value)) return;
  // A cell being edited commits on the key (ResultGrid); its code is
  // generated now instead of after the debounce.
  await nextTick();
  if (!pending.value) return;
  clearTimeout(codeTimer);
  await generate();
  if (!applyOpen.value && !modalOpen()) reviewApply();
}

/** A line of "Mensajes": a statement's outcome, a server message or an error. */
interface Entry {
  level: MessageLevel;
  text: string;
  code?: string | null;
  /** 1-based line of the script that ran, and the error's position in it. */
  line?: number | null;
  offset?: number | null;
}

/** "120 filas" or "5.000 filas (se muestran 1.000)": one message each, not glued pieces. */
function rowsText(r: StatementResult) {
  const rows = totalText(r);
  return r.truncated && !totalUnknown(r)
    ? t('results:messages.rowsShown', { count: r.total_rows, rows, shown: r.rows.length.toLocaleString(locale()) })
    : t('results:messages.rows', { count: r.total_rows, rows });
}

/** "5.000", or "5.000+" when that's only as far as it counted. */
function totalText(r: StatementResult) {
  const n = r.total_rows.toLocaleString(locale());
  return totalUnknown(r) ? `${n}+` : n;
}

/** "INSERT 0 3 · 3 filas afectadas · 12 ms": a statement of a run statement by statement. */
function statementEntry(r: StatementResult): Entry {
  const parts: string[] = [];
  if (r.tag) parts.push(r.tag);
  if (r.columns.length) {
    parts.push(rowsText(r));
  } else if (r.rows_affected != null) {
    parts.push(t('results:messages.affected', { count: r.rows_affected, rows: r.rows_affected.toLocaleString(locale()) }));
  } else if (!r.tag) {
    parts.push(t('results:messages.completed'));
  }
  if (r.elapsed_ms != null) parts.push(t('results:messages.elapsed', { ms: r.elapsed_ms.toLocaleString(locale()) }));
  return { level: 'info', text: parts.join(' · '), line: r.line ?? null, offset: r.offset ?? null };
}

/** Statement by statement (results carry their statement, messages a log):
 *  each statement's messages and errors, then its outcome, in script order. */
function scriptEntries(o: QueryOutcome): Entry[] {
  const log = o.log ?? [];
  const errors = [...(o.errors ?? [])];
  const fromLog = (m: Message): Entry => {
    let offset: number | null = null;
    if (m.level === 'error') {
      const k = errors.findIndex((e) => e.message === m.text && e.statement === m.statement);
      if (k >= 0) offset = errors.splice(k, 1)[0].offset;
    }
    return { level: m.level, text: tb(m.text), code: m.code, line: m.line, offset };
  };
  const out: Entry[] = [];
  const stmts = [...new Set([...o.results.map((r) => r.statement), ...log.map((m) => m.statement)])]
    .filter((s): s is number => s != null)
    .sort((a, b) => a - b);
  for (const s of stmts) {
    for (const m of log) if (m.statement === s) out.push(fromLog(m));
    for (const r of o.results) if (r.statement === s) out.push(statementEntry(r));
  }
  for (const r of o.results) if (r.statement == null) out.push(statementEntry(r));
  for (const m of log) if (m.statement == null) out.push(fromLog(m));
  // Messages a driver pushed as plain text after its last logged one.
  const logged = log.filter((m) => m.level !== 'error').length;
  for (const m of o.messages.slice(logged)) out.push({ level: 'info', text: tb(m) });
  if (o.error && !log.some((m) => m.level === 'error')) out.push({ level: 'error', text: tb(o.error) });
  return out;
}

const messages = computed<Entry[]>(() => {
  const o = props.outcome;
  if (!o) return [];
  if (o.log?.length || o.results.some((r) => r.statement != null)) return scriptEntries(o);
  const out: Entry[] = [];
  o.results.forEach((r, i) => {
    if (r.columns.length) {
      out.push({ level: 'info', text: t('results:messages.statement', { n: i + 1, text: rowsText(r) }) });
    } else if (r.rows_affected !== null) {
      out.push({ level: 'info', text: t('results:messages.statement', { n: i + 1, text: t('results:messages.affected', { count: r.rows_affected, rows: r.rows_affected.toLocaleString(locale()) }) }) });
    } else {
      out.push({ level: 'info', text: t('results:messages.statement', { n: i + 1, text: t('results:messages.completed') }) });
    }
  });
  for (const m of o.messages) out.push({ level: 'info', text: tb(m) });
  if (o.error) out.push({ level: 'error', text: tb(o.error) });
  return out;
});

const showLines = computed(() => props.lineOffset != null);
/** "Completado" / "Completado con errores" and the total time (as SSMS). */
const statusText = computed(() => {
  const o = props.outcome;
  if (!o || props.running) return '';
  const failed = !!o.error || !!o.errors?.length;
  return `${failed ? t('results:status.doneWithErrors') : t('results:status.done')} · ${t('results:messages.elapsed', { ms: o.elapsed_ms.toLocaleString(locale()) })}`;
});
/** What a screen reader announces when a run starts and ends (the hidden
 *  live region): "Ejecutando…", then the status and the first error. */
const liveText = computed(() => {
  if (props.running) return t('results:running');
  const err = props.outcome?.error ?? props.outcome?.errors?.[0]?.message;
  return statusText.value && err ? `${statusText.value}. ${tb(err)}` : statusText.value;
});

// -- paused tabs: what the pane shows, kept while its rows are released ----------------------
/** The chart and map as the user left them. */
const chartKept = shallowRef<ChartState | null>(props.restore?.chart ?? null);
const mapKept = shallowRef<MapSettings | null>(props.restore?.map ?? null);
const pivotKept = shallowRef<PivotSettings | null>(props.restore?.pivot ?? null);
function onChartSettings(s: ChartState) {
  chartKept.value = s;
  emit('update:chartSettings', s);
}
function onMapSettings(m: MapSettings) {
  mapKept.value = m;
  emit('update:mapSettings', m);
}
function onPivotSettings(p: PivotSettings) {
  pivotKept.value = p;
  emit('update:pivotSettings', p);
}
/** The restored grid's start, for its first mount only. */
const gridStart = shallowRef<GridState | null>(props.restore?.grid ?? null);
if (props.restore) {
  const r = props.restore;
  show.value = r.view;
  picked.value = true;
  for (const [i, keys] of Object.entries(r.sorts)) {
    active.value = Number(i);
    onSort(keys);
  }
  active.value = r.active;
  // A grid mounted later (another sub-result) starts as any other.
  onMounted(() => { void nextTick(() => { gridStart.value = null; }); });
}

/** Something here would be lost with the pane: edits not applied, an open dialog. */
function busy() {
  return pending.value || applyOpen.value || applying.value || docOpen.value || !!exporting.value;
}

/** What the pane shows, and its outcome with the rows as they arrived (so
 *  "no sort" still goes back to that order after a pause). */
function capture(): { pane: PaneState; outcome: QueryOutcome } {
  const outcome = props.outcome!;
  const sorts: PaneState['sorts'] = {};
  for (const [i, keys] of Object.entries(localSort)) if (keys.length) sorts[Number(i)] = keys.map((k) => ({ ...k }));
  return {
    pane: {
      active: active.value, view: show.value, sorts, grid: grid.value?.viewState() ?? null,
      chart: chartKept.value, map: mapKept.value, pivot: pivotKept.value,
    },
    outcome: { ...outcome, results: outcome.results.map((x) => ({ ...x, rows: arrived.of(x.rows) })) },
  };
}
defineExpose({ busy, capture });
</script>

<template>
  <div ref="root" class="rp" @keydown="onPaneKey">
    <div class="sr-only" aria-live="polite" aria-atomic="true">{{ liveText }}</div>
    <div class="nm-subtabs">
      <!-- Before the sub-tabs: the query editor's "Fijar" for its only result. -->
      <slot name="lead" />
      <button
        v-for="s in sets"
        :key="s.i"
        class="nm-subtab"
        :class="{ active: active === s.i }"
        @click="pick(s.i)"
      >
        <template v-if="labels?.[s.i]">{{ labels[s.i] }}</template>
        <template v-else>{{ $t('results:tabs.result') }} {{ sets.length > 1 ? s.i + 1 : '' }}</template>
        <span
          v-if="badgeOf(s.i).action"
          class="rp-count rp-count-action"
          :class="{ counting: badgeOf(s.i).action === 'cancel' }"
          role="button"
          tabindex="0"
          :title="badgeOf(s.i).tip ?? undefined"
          :aria-label="badgeOf(s.i).tip ?? undefined"
          @click.stop="onBadge(s.i)"
          @keydown.enter.stop.prevent="onBadge(s.i)"
          @keydown.space.stop.prevent="onBadge(s.i)"
        ><el-icon v-if="badgeOf(s.i).action === 'cancel'" class="is-loading rp-count-spin"><ei-loading /></el-icon>{{ badgeOf(s.i).text }}</span>
        <span v-else class="rp-count">{{ badgeOf(s.i).text }}</span>
      </button>
      <button v-if="outcome?.plans.length" class="nm-subtab" :class="{ active: active === 'plan' }" @click="pick('plan')">
        <el-icon><ei-share /></el-icon> {{ $t('results:tabs.plan') }}
      </button>
      <button class="nm-subtab" :class="{ active: active === 'messages' }" @click="pick('messages')">
        {{ $t('results:tabs.messages') }}
        <el-icon v-if="outcome?.error" color="var(--nm-danger)"><ei-circle-close-filled /></el-icon>
      </button>
      <div class="nm-spacer" />
      <button
        v-if="insertTarget && outcome && !outcome.error && (current || !sets.length)"
        class="rp-export"
        :class="{ off: !canInsert }"
        :aria-disabled="!canInsert"
        :title="insertReason ? $t('results:insert.cant', { reason: insertReason }) : undefined"
        @click="addRow"
      >
        <el-icon><ei-plus /></el-icon> {{ addsDocuments && documentLanguage(editSource?.language) ? $t('results:insert.addDocument') : $t('results:insert.addRow') }}
      </button>
      <button
        v-if="current && view === 'table'"
        class="rp-export"
        :class="{ on: finder.open }"
        :aria-pressed="finder.open"
        :aria-label="$t('results:search.open', { key: findKey })"
        :title="$t('results:search.open', { key: findKey })"
        @click="finder.open ? finder.close() : openSearch()"
      >
        <el-icon><ei-search /></el-icon>
      </button>
      <el-dropdown v-if="current" trigger="click" @command="onExportCommand">
        <button class="rp-export" :title="$t('results:export.title')">
          <el-icon><ei-download /></el-icon> {{ $t('common:export') }} <el-icon><ei-arrow-down /></el-icon>
        </button>
        <template #dropdown>
          <el-dropdown-menu>
            <el-dropdown-item command="advanced">
              <span class="rp-menu-row"><span>{{ $t('results:export.advanced') }}</span><kbd>{{ bindingLabel('results.export') }}</kbd></span>
            </el-dropdown-item>
            <el-dropdown-item v-for="(f, i) in EXPORT_FORMATS" :key="f.id" :command="f.id" :divided="i === 0">{{ $t(`results:export.format.${f.id}`, f.label) }}</el-dropdown-item>
          </el-dropdown-menu>
        </template>
      </el-dropdown>
      <div v-if="current" class="rp-mode" role="group" :aria-label="$t('results:view.label')">
        <button :aria-label="$t('results:view.table')" :class="{ on: view === 'table' }" :title="$t('results:view.table')" @click="setView('table')"><el-icon><ei-grid /></el-icon></button>
        <button :aria-label="$t('results:view.tree')" :class="{ on: view === 'tree' }" :title="$t('results:view.tree')" @click="setView('tree')"><span class="rp-json">{ }</span></button>
        <button :aria-label="$t('results:view.chart')" :class="{ on: view === 'chart' }" :title="$t('results:view.chart')" @click="setView('chart')"><el-icon><ei-histogram /></el-icon></button>
        <button :aria-label="$t('results:view.pivot')" :class="{ on: view === 'pivot' }" :title="$t('results:view.pivot')" @click="setView('pivot')"><el-icon><ei-data-board /></el-icon></button>
        <button v-if="spatial" :aria-label="$t('results:view.map')" :class="{ on: view === 'map' }" :title="$t('results:view.map')" @click="setView('map')"><el-icon><ei-map-location /></el-icon></button>
      </div>
      <!-- A notebook cell's charts (add, rename, remove, switch). -->
      <slot v-if="current && view === 'chart'" name="chartTabs" />
      <span v-if="stats" class="rp-status rp-stats" :title="statsTitle">{{ statsText }}</span>
      <template v-if="!hideStatus">
        <span v-if="running" class="rp-status"><el-icon class="is-loading"><ei-loading /></el-icon> {{ $t('results:running') }}</span>
        <span v-else-if="outcome" class="rp-status">{{ outcome.elapsed_ms.toLocaleString(locale()) }} ms</span>
      </template>
    </div>

    <div v-if="pending && ((view !== 'chart' && view !== 'pivot' && view !== 'map') || !current)" class="rp-edits">
      <div class="rp-edits-bar">
        <el-icon><ei-edit /></el-icon>
        <span>{{ summary }}</span>
        <div class="nm-spacer" />
        <!-- Not :loading: Element Plus disables a loading button, and this one reopens the running save. -->
        <el-button v-if="applying" size="small" type="primary" @click="reviewApply">
          <el-icon class="is-loading"><ei-loading /></el-icon>&nbsp;{{ $t('tasks:dialogs.saving') }}
        </el-button>
        <el-button v-else size="small" type="primary" :disabled="!code" @click="reviewApply">{{ $t('applyEdits:save') }}</el-button>
        <el-button size="small" :disabled="!code || applying" @click="addToQuery">{{ $t('results:edit.addToQuery') }}</el-button>
        <el-button size="small" :disabled="!code" @click="copyCode">{{ $t('common:copy') }}</el-button>
        <el-button size="small" text :disabled="applying" @click="discard">{{ $t('results:edit.discard') }}</el-button>
      </div>
      <div v-if="editNote" class="rp-edits-note">{{ editNote }}</div>
      <div v-if="codeError" class="rp-edits-note err">{{ codeError }}</div>
    </div>
    <div v-if="!outcome && !running" class="rp-empty nm-muted">
      <i18next :translation="$t('results:empty')"><template #key><kbd>{{ bindingLabel('editor.run') }}</kbd></template></i18next>
    </div>
    <PlanView v-else-if="active === 'plan' && outcome?.plans.length" :plans="outcome.plans" :context="source && !source.notebookTab ? { connectionId: source.connectionId, database: source.database } : null" />
    <template v-else-if="current">
      <div v-if="current.truncated" class="rp-trunc">
        {{ $t(sortedLoaded ? 'results:truncatedSorted' : 'results:truncated', { shown: current.rows.length.toLocaleString(locale()), total: totalText(current) }) }}
      </div>
      <VectorSearchStats v-if="searchRun" :run="searchRun" :columns="current.columns" :rows="current.rows" :key-columns="searchKeys" :time-ms="outcome?.elapsed_ms ?? null" />
      <VectorSearchDialog
        v-if="searchPanel" :connection-id="searchPanel.connectionId" :database="searchPanel.database" :object="searchPanel.object"
        :initial="{ column: searchPanel.column, vector: searchPanel.vector, filters: searchPanel.filters }" @close="searchPanel = null"
      />
      <GridSearchBar
        v-if="finder.open && view === 'table'"
        ref="searchBar"
        :s="finder"
        :columns="current.columns.length"
        :loaded="current.truncated ? current.rows.length : null"
        :r="rep"
        :replace-reason="replaceReason"
        :replace-key="replaceKey"
        :scope-column="scopeColumnName"
        @go="goMatch"
        @close="finder.close()"
        @toggle-replace="toggleReplace"
        @replace-text="(v: string) => { rep.text = v; }"
        @scope="(x: ReplaceScope) => chooseScope(x)"
        @replace-one="replaceOne"
        @replace-all="replaceAll"
        @undo-replace="undoReplace"
        @stop="rep.busy?.cancel?.()"
      />
      <ChartView
        v-if="view === 'chart'"
        :key="`${active}:${chartKey ?? ''}`"
        :columns="current.columns"
        :rows="current.rows"
        :settings="chartKept ?? chartSettings"
        :stored-points="chartKept?.points ?? chartPoints"
        :stored-aggregate="chartKept ? chartKept.aggregate : chartAggregate"
        :source="chartSource"
        :whole-by-default="chartWholeByDefault"
        @update:settings="onChartSettings"
      />
      <PivotView
        v-else-if="view === 'pivot'"
        :key="`pivot-${active}`"
        :columns="current.columns"
        :rows="current.rows"
        :truncated="current.truncated"
        :total-rows="current.total_rows"
        :source="chartSource"
        :settings="pivotKept ?? pivotSettings"
        :title="title"
        @update:settings="onPivotSettings"
      />
      <MapView
        v-else-if="view === 'map'"
        :key="`map-${active}`"
        :columns="current.columns"
        :rows="current.rows"
        :detected="spatial"
        :settings="mapKept ?? mapSettings"
        @update:settings="onMapSettings"
      />
      <JsonTreeView
        v-else-if="view === 'tree'"
        :columns="current.columns"
        :rows="gridRows"
        :edits="gridEdits"
        :deleted="currentDeletes"
        :added="currentAdded.length"
        :filterable="filterable"
        :editable="canEdit && !applying"
        :no-edit-reason="noEditReason"
        :insertable="canInsert"
        :deletable="canDelete && !applying"
        :no-delete-reason="noDeleteReason"
        :cell-source="cellSource"
        @edit="onEdit"
        @delete="onDelete"
        @filter="(c, st) => emit('filter', c, st)"
      />
      <template v-else>
      <ResultGrid
        ref="grid"
        :initial-state="gridStart"
        :columns="current.columns"
        :rows="shownRows"
        :copy-context="{ table: table ?? null, dialect: dialect ?? '', keyColumns, script: copyScript }"
        :editable="canEdit && !applying"
        :no-edit-reason="noEditReason"
        :read-only-columns="readOnlyColumns"
        :edits="shownEdits"
        :deleted="shownDeletes"
        :deletable="canDelete && !applying"
        :no-delete-reason="noDeleteReason"
        :filterable="filterable"
        :filters="filters"
        :added="currentAdded.length"
        :insertable="canInsert"
        sortable
        :sort="gridSort"
        :loaded-of="current.truncated ? current.total_rows : null"
        :links="links"
        :cell-hints="hints"
        :lookup="lookupFor"
        :row-numbers="searchView"
        :filtered="!!searchView"
        :highlight="finder.re"
        :highlight-column="finder.scope"
        :current="searchCurrent"
        :only-columns="finder.columnsShown"
        :marks="searchMarks"
        :similar-columns="similarColumns"
        :cell-source="cellSource"
        @follow="(l, r) => follow(l, toFull(r))"
        @similar="(r, c, panel) => findSimilar(toFull(r), c, panel)"
        @edit-start="ensureHints"
        @edit="(r, c, v, bytes) => onEdit(toFull(r), c, v, bytes)"
        @delete="(rows, mark) => onDelete(rows.map(toFull), mark)"
        @add="addRow"
        @filter="(c, st) => emit('filter', c, st)"
        @sort="onSort"
      />
      </template>
    </template>
    <div v-else class="rp-messages nm-selectable">
      <div v-for="(m, i) in messages" :key="i" :class="['rp-msg', m.level]">
        <button
          v-if="showLines && m.line != null"
          class="rp-msg-line"
          :title="$t('results:messages.goToLine')"
          @click="emit('goto', { offset: m.offset ?? null, line: m.line ?? null })"
        >{{ $t('results:messages.line', { line: m.line + (lineOffset ?? 0) }) }}</button>
        <span v-if="m.code" class="rp-msg-code">{{ m.code }}</span>
        <span>{{ m.text }}</span>
      </div>
      <div v-if="running" class="rp-msg rp-msg-status"><el-icon class="is-loading"><ei-loading /></el-icon> {{ $t('results:running') }}</div>
      <div v-else-if="statusText" class="rp-msg rp-msg-status">{{ statusText }}</div>
      <!-- Next to the error: the parent's own action (QueryView: "Analizar con IA"). -->
      <slot v-if="outcome?.error && !running" name="error-action" />
    </div>
    <AddDocumentDialog
      :open="docOpen"
      :documents="documentLanguage(editSource?.language)"
      :fields="current?.columns.map((c) => c.name) ?? []"
      :columns="current?.columns ?? []"
      @close="docOpen = false"
      @add="addDocuments"
    />
    <ExportDialog
      v-if="exporting && current"
      :columns="current.columns"
      :rows="current.rows"
      :total-rows="current.total_rows"
      :truncated="current.truncated"
      :source="exportSource"
      :title="title ?? $t('results:defaultFileName')"
      :dialect="dialect ?? ''"
      :initial-format="exporting.format"
      :found="searchFound"
      @close="exporting = null"
    />
      <el-dialog
        v-model="applyOpen" :title="$t('applyEdits:title')" width="720px" append-to-body
        :close-on-click-modal="!applying" :close-on-press-escape="!applying" :show-close="!applying"
      >
      <p v-if="!applying" class="rp-apply-hint">{{ applyHint }}</p>
      <section v-if="!applying && impactShown" class="rp-impact" :aria-label="$t('applyEdits:impact.title')">
        <div class="rp-impact-title">{{ $t('applyEdits:impact.title') }}</div>
        <div v-if="impactLoading" class="rp-impact-note"><el-icon class="is-loading"><ei-loading /></el-icon>{{ $t('applyEdits:impact.loading') }}</div>
        <div v-else-if="impactError" class="rp-impact-note">{{ $t('applyEdits:impact.error', { error: impactError }) }}</div>
        <template v-else-if="impact">
          <div v-if="!impact.enforced" class="rp-impact-note">{{ $t('applyEdits:impact.notEnforced') }}</div>
          <ul v-else class="rp-impact-tree">
            <li v-for="row in impactList" :key="row.id" class="rp-impact-row" :class="`is-${row.node.action}`" :style="{ paddingLeft: `${row.depth * 18}px` }">
              <span class="rp-impact-tag">{{ actionLabel(row.node.action) }}</span>
              <span class="rp-impact-table nm-selectable" :title="row.node.constraint ?? ''">{{ tableLabel(row.node.table) }}</span>
              <span class="rp-impact-text">{{ $t(impactText(row.node).key, impactText(row.node).values) }}</span>
              <span v-if="row.node.repeated" class="rp-impact-muted">{{ $t('applyEdits:impact.repeated') }}</span>
              <span v-if="row.node.truncated" class="rp-impact-muted">{{ $t('applyEdits:impact.truncated') }}</span>
              <el-button v-if="row.depth === 0 && impactFilters(row.node)" link type="primary" size="small" @click="openImpact(row.node)">{{ $t('applyEdits:impact.open') }}</el-button>
            </li>
          </ul>
          <div v-if="impact.enforced && impact.blocking" class="rp-apply-error" role="alert"><el-icon><ei-circle-close-filled /></el-icon><span>{{ $t('applyEdits:impact.blocked', { count: impact.blocking }) }}</span></div>
          <div v-if="impact.partial" class="rp-impact-note">{{ $t(`applyEdits:impact.partial.${impact.partial}`) }}</div>
        </template>
      </section>
      <pre class="rp-apply-code nm-selectable">{{ applying ? applyingCode : code }}</pre>
      <div v-if="applyError" class="rp-apply-error" role="alert"><el-icon><ei-circle-close-filled /></el-icon><span>{{ applyError }}</span></div>
      <template #footer>
        <div class="rp-apply-foot">
          <el-button @click="copyCode">{{ $t('common:copy') }}</el-button>
          <el-button :disabled="applying" @click="applyOpen = false; addToQuery()">{{ $t('results:edit.addToQuery') }}</el-button>
          <span class="rp-apply-sp" />
          <el-button v-if="applying" @click="applyInBackground">{{ $t('tasks:panel.background') }}</el-button>
          <el-button :disabled="applyCancelling" @click="cancelApply">{{ $t('common:cancel') }}</el-button>
          <el-button type="primary" :loading="applying" @click="applyEdits">{{ $t('applyEdits:run') }}</el-button>
        </div>
      </template>
    </el-dialog>
</div>
</template>

<style scoped>
.rp { display: flex; flex-direction: column; min-height: 0; height: 100%; }
.rp-count {
  font-size: 10.5px;
  padding: 0 5px;
  border-radius: 8px;
  background: var(--ide-button-2);
  color: var(--nm-text);
  letter-spacing: 0;
}
.rp-count-action {
  cursor: pointer;
  text-decoration: underline dotted;
  text-underline-offset: 2px;
}
.rp-count-action:hover,
.rp-count-action:focus-visible {
  background: var(--nm-accent);
  color: #fff;
  outline: none;
}
.rp-count-action.counting {
  font-style: italic;
  text-decoration: none;
}
.rp-count-spin {
  margin-right: 3px;
  vertical-align: -1px;
}
.rp-export {
  display: inline-flex; align-items: center; gap: 4px; margin: 0 2px; padding: 2px 8px; align-self: center;
  font: inherit; font-size: 11.5px; color: var(--nm-text); background: transparent;
  border: 1px solid var(--nm-border); border-radius: 3px; cursor: pointer;
}
.rp-export.off { opacity: 0.5; cursor: default; }
.rp-export.on { color: var(--nm-text-strong); border-color: var(--ide-focus); background: color-mix(in srgb, var(--ide-focus) 18%, transparent); }
.rp-export:hover:not(.off) { color: var(--nm-text-strong); border-color: var(--nm-border-hover); }
.rp-menu-row { display: flex; justify-content: space-between; gap: 24px; width: 100%; }
.rp-menu-row kbd { font-family: var(--nm-mono); font-size: 11px; color: var(--nm-text-dim); }
.rp-mode { display: inline-flex; margin: 0 6px; border: 1px solid var(--nm-border); border-radius: 3px; overflow: hidden; align-self: center; }
.rp-mode button { display: inline-flex; align-items: center; padding: 2px 7px; border: none; background: transparent; color: var(--nm-text-dim); cursor: pointer; }
.rp-mode button.on { background: var(--ide-selection); color: var(--nm-text-strong); }
.rp-json { font-family: var(--nm-mono); font-size: 11px; font-weight: 600; line-height: 1; }
.rp-mode button:hover { color: var(--nm-text-strong); }
.rp-stats { color: var(--nm-text); font-variant-numeric: tabular-nums; }
.rp-status { display: inline-flex; align-items: center; gap: 4px; padding: 0 10px; font-size: 11.5px; color: var(--nm-text-dim); }
.rp-empty { padding: 16px; }
.rp-empty kbd { font-family: var(--nm-mono); padding: 0 4px; border: 1px solid var(--nm-border); border-radius: 3px; }
.rp-trunc { padding: 3px 10px; font-size: 11.5px; color: var(--nm-warning); border-bottom: 1px solid var(--nm-border-soft); }
.rp-messages { flex: 1; overflow: auto; padding: 8px 12px; font-family: var(--nm-mono); font-size: 12px; }
/* A run of text with no space (a JSON value, a CSV row, a long error) wraps
   too: left on one line, a big message made a line millions of pixels wide,
   and the web view drew all of it on every step of a sideways scroll (#281). */
.rp-msg { padding: 2px 0; white-space: pre-wrap; overflow-wrap: anywhere; }
.rp-msg.error { color: var(--nm-danger); }
.rp-msg.warning { color: var(--nm-warning); }
.rp-msg-line {
  margin-right: 6px; padding: 0; font: inherit; color: var(--ide-focus, var(--nm-text-dim));
  background: transparent; border: none; cursor: pointer; text-decoration: underline dotted;
}
.rp-msg-line:hover { text-decoration: underline; }
.rp-msg-code { margin-right: 6px; padding: 0 4px; border-radius: 3px; background: var(--ide-button-2); color: var(--nm-text); }
.rp-msg-status { margin-top: 6px; color: var(--nm-text-dim); }
.rp-edits { border-bottom: 1px solid var(--nm-border); background: color-mix(in srgb, var(--nm-warning) 6%, transparent); }
.rp-edits-bar { display: flex; align-items: center; gap: 6px; padding: 4px 8px; font-size: 12px; color: var(--nm-text); }
.rp-edits-bar .el-icon { color: var(--nm-warning); }
.rp-edits-note { padding: 0 10px 4px; font-size: 11.5px; color: var(--nm-text-dim); }
.rp-edits-note.err { color: var(--nm-danger); }
.rp-apply-foot { display: flex; align-items: center; gap: 8px; }
.rp-apply-foot .el-button { margin: 0; }
.rp-apply-sp { flex: 1; }
.rp-apply-hint { margin: 0 0 8px; color: var(--nm-text-dim); font-size: 12.5px; }
.rp-apply-code { margin: 0; padding: 10px 12px; max-height: 50vh; overflow: auto; border: 1px solid var(--nm-border); border-radius: 4px; background: var(--ide-editor, var(--nm-bg-elev)); font-family: var(--nm-mono); font-size: 12.5px; color: var(--nm-text-strong); white-space: pre-wrap; }
.rp-apply-error { display: flex; gap: 6px; margin-top: 10px; padding: 8px 10px; border-radius: 3px; color: var(--nm-text); border: 1px solid color-mix(in srgb, var(--nm-danger) 50%, transparent); background: color-mix(in srgb, var(--nm-danger) 10%, transparent); white-space: pre-wrap; word-break: break-word; }
.rp-apply-error .el-icon { color: var(--nm-danger); margin-top: 2px; flex: none; }
.rp-impact { margin: 0 0 10px; padding: 8px 10px; border: 1px solid var(--nm-border); border-radius: 4px; font-size: 12.5px; }
.rp-impact .rp-apply-error { margin-top: 8px; }
.rp-impact-title { font-weight: 600; color: var(--nm-text-strong); margin-bottom: 6px; }
.rp-impact-note { display: flex; align-items: center; gap: 6px; color: var(--nm-text-dim); margin-top: 4px; }
.rp-impact-tree { list-style: none; margin: 0; padding: 0; max-height: 30vh; overflow: auto; }
.rp-impact-row { display: flex; align-items: baseline; gap: 8px; padding: 2px 0; color: var(--nm-text); }
.rp-impact-tag { flex: none; min-width: 84px; font-family: var(--nm-mono); font-size: 11px; color: var(--nm-text-dim); }
.rp-impact-row.is-cascade .rp-impact-tag { color: var(--nm-warning, var(--nm-text-dim)); }
.rp-impact-row.is-block .rp-impact-tag { color: var(--nm-danger); }
.rp-impact-table { font-family: var(--nm-mono); color: var(--nm-text-strong); }
.rp-impact-muted { color: var(--nm-text-dim); }
</style>
