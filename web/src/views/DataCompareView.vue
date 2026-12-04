<script setup lang="ts">
import { ensureConnectedOrTell } from '../composables/connectionGate';
import { computed, markRaw, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { listen } from '@tauri-apps/api/event';
import { ElMessage } from 'element-plus';
import { confirmBox } from '../composables/confirm';
import { useTranslation } from 'i18next-vue';
import { api, errorKind, errorMessage } from '../api/client';
import { aiTaskApi } from '../api/aiTask';
import { asker, providerLabel } from '../composables/aiTask';
import { markdownParts } from '../composables/markdown';
import { useUiStore } from '../stores/ui';
import { dataCompareApi, type AiFilter, type DataCompareProgress, type DataCompareResult, type DataRow, type DataRows, type DataScript, type DataSide, type Dir, type QuerySide, type RowKind } from '../api/dataCompare';
import type { Cell, ColumnInfo, DbObject, ObjectRef, QueryProgress, ResultColumn, SortKey } from '../api/types';
import DataCompareQueries from '../components/DataCompareQueries.vue';
import ExportDialog, { type CompareExport } from '../components/ExportDialog.vue';
import { DEFAULT_FORM, WHOLE_ROWS, columnTable, comparedPairs, keySignature, mergePairs, queryOptions, sideSignature, wholeQuery, withKey, type KeySource, type PairRow, type ToleranceForm } from '../composables/queryCompare';
import { groups, singleTable } from '../composables/queryKey';
import { columnKind, menuFor, type ColumnFilter, type FilterOp } from '../composables/gridFilter';
import { nextSort } from '../composables/gridSort';
import { newQuery } from '../composables/actions';
import { listOf, locale } from '../i18n';
import { tb } from '../i18n/backend';
import { dbKey, objKey, useConnectionsStore } from '../stores/connections';
import { useTabsStore, type DataCompareTab, type QueryComparePick } from '../stores/tabs';
import { formatElapsed, startTask, useTasksStore, type TaskHandle } from '../stores/tasks';
import { trackFeature } from '../composables/telemetry';
import { vectorDiffPreview, vectorPreview, type VectorDiff, type VectorPreview } from '../composables/vector';
import type { VectorMeta } from '../api/types';
import VectorValue from '../components/VectorValue.vue';
import CellViewer from '../components/CellViewer.vue';

// Data compare (docs/data-compare.md): a table's rows (left) against
// another table's (right), by key; then a script, in the target engine's
// language, that makes one side like the other. Nothing runs without the
// user's click.

const props = defineProps<{ tab: DataCompareTab }>();
const conns = useConnectionsStore();
const { t } = useTranslation();

interface Pick { connectionId: string; database: string; table: string }
const tableId = (o: ObjectRef | null) => (o ? `${o.schema ?? ''}\u0001${o.name}` : '');
/** Last time's picks (restored with the app), when their connections still exist. */
const kept = (s: 'left' | 'right') => {
  const p = props.tab.picks?.[s];
  return p && conns.byId(p.connectionId) ? { connectionId: p.connectionId, database: p.database, table: p.table ?? '' } : null;
};
const left = reactive<Pick>(kept('left') ?? { connectionId: props.tab.connectionId, database: props.tab.database, table: tableId(props.tab.object) });
const right = reactive<Pick>(kept('right') ?? { connectionId: props.tab.connectionId, database: props.tab.database, table: '' });

// -- two queries instead of two tables ("Comparar con el origen…", docs/data-compare.md,
// "Comparing two queries"): each side's query read whole, columns paired by the user,
// values compared with a tolerance; read-only, so no arrows and no script. --------------
const mode = ref<'tables' | 'queries'>(props.tab.picks?.mode ?? 'tables');
const readOnly = computed(() => mode.value === 'queries');
/** Last time's query sides, when their connections still exist. */
const keptQuery = (s: 'left' | 'right'): QueryComparePick | null => {
  const q = props.tab.picks?.queries?.[s];
  return q ? { ...q, connectionId: q.connectionId && conns.byId(q.connectionId) ? q.connectionId : '' } : null;
};
const qLeft = ref<QueryComparePick>(keptQuery('left') ?? { connectionId: props.tab.connectionId, database: props.tab.database, query: '' });
const qRight = ref<QueryComparePick>(keptQuery('right') ?? { connectionId: '', database: '', query: '' });
/** The column table: each left column, its pair on the right and the key. */
const pairs = ref<PairRow[]>([]);
/** The key of the table compare just turned into queries ("Pasar a
 *  consultas"): the column table takes it when the columns are first read. */
const tableKey = ref<string[]>([]);
/** Each result's columns, as last read, and what they were read for. */
const qColumns = reactive<{ left: ResultColumn[]; right: ResultColumn[] }>({ left: [], right: [] });
const readFor = reactive({ left: '', right: '' });
const form = ref<ToleranceForm>({ ...DEFAULT_FORM });
const columnsStale = computed(() => !pairs.value.length || readFor.left !== sideSignature(qLeft.value) || readFor.right !== sideSignature(qRight.value));
/** DAX answers BLANK as NULL: once a side is a model, NULL is BLANK (the user can turn it off). */
const againstModel = computed(() => [qLeft.value, qRight.value].some((q) => conns.driverOf(q.connectionId)?.language === 'dax'));
watch(againstModel, (dax) => { if (dax) form.value.nullAsBlank = true; }, { immediate: true });
const querySide = (q: QueryComparePick): QuerySide => ({ connection_id: q.connectionId, database: q.database, query: q.query });
/** The right side's name of each compared column of the last query compare (its header's tooltip). */
const rightNames = ref<string[]>([]);
/** Reads both results' columns (each query stops at its first row) and pairs them,
 *  keeping the user's pairs and key where the columns are still there. */
async function readColumns(run: string): Promise<void> {
  // Which side failed, in what the user reads; a cancel stays a cancel.
  const read = (q: QueryComparePick, s: 'left' | 'right') => dataCompareApi.queryColumns(querySide(q), `${run}:${s}`)
    .catch((e) => {
      throw { kind: errorKind(e) ?? 'sql', message: t('dataCompare:query.sideError', { side: t(`dataCompare:${s}`), error: errorMessage(e) }) };
    });
  const asked = [sideSignature(qLeft.value), sideSignature(qRight.value)];
  const [l, r] = await Promise.all([read(qLeft.value, 'left'), read(qRight.value, 'right')]);
  qColumns.left = l.columns;
  qColumns.right = r.columns;
  const firstRead = !pairs.value.length;
  const grouped = [qLeft.value, qRight.value].some((q) => {
    const d = conns.driverOf(q.connectionId);
    return groups(q.query, d?.language, d?.dialect ?? '');
  });
  const fresh = columnTable(l.columns, r.columns, l.sample, r.sample, grouped);
  let rows = mergePairs(pairs.value, fresh.rows, r.columns);
  let source: KeySource | null = firstRead ? fresh.source : null;
  if (tableKey.value.length) {
    // Just turned from a table compare: its key, once (the user's after that).
    const keyed = withKey(rows, tableKey.value);
    if (keyed !== rows) source = { kind: 'tableCompare' };
    rows = keyed;
    tableKey.value = [];
  } else if (firstRead && fresh.source.kind !== 'model') {
    // The key of the one table a side's query reads beats any guess.
    const found = (await catalogKey(qLeft.value, 'left', rows)) ?? (await catalogKey(qRight.value, 'right', rows));
    if (found) ({ rows, source } = found);
  }
  pairs.value = rows;
  if (source) keySource.value = { ...source, key: keySignature(rows) };
  [readFor.left, readFor.right] = asked;
}
/** Why the key is what it is, and the key it was then (a key the user
 *  changed since has no reason to show). */
const keySource = ref<(KeySource & { key: string }) | null>(null);
watch(pairs, (p) => { if (!p.length) keySource.value = null; });
/** The primary key, else a unique index, of the one table a side's query
 *  reads (`SELECT … FROM t …`), as the column table's key; null when there's
 *  none, the catalog can't say, or a key column isn't among the pairs. */
async function catalogKey(q: QueryComparePick, side: 'left' | 'right', rows: PairRow[]): Promise<{ rows: PairRow[]; source: KeySource } | null> {
  const d = conns.driverOf(q.connectionId);
  const parts = d ? singleTable(q.query, d.language, d.dialect) : null;
  if (!d || !parts) return null;
  const object: ObjectRef = { kind: 'table', schema: parts.length > 1 ? parts[parts.length - 2] : null, name: parts[parts.length - 1] };
  const database = parts.length === 3 ? parts[0] : q.database;
  const table = parts.join('.');
  const asKey = (columns: string[], source: KeySource) => {
    const lower = columns.map((c) => c.toLowerCase());
    // A right-hand key names right columns: the key marks their left pairs.
    const names = side === 'left' ? columns : rows.filter((r) => r.right && lower.includes(r.right.toLowerCase())).map((r) => r.left);
    if (names.length !== columns.length) return null;
    const keyed = withKey(rows, names);
    return keyed === rows ? null : { rows: keyed, source };
  };
  const columns = await api.getColumns(q.connectionId, database, object).catch((): ColumnInfo[] => []);
  const pk = columns.filter((c) => c.primary_key).map((c) => c.name);
  if (pk.length) return asKey(pk, { kind: 'primaryKey', table });
  if (!d.supports_index_usage) return null;
  const report = await api.getIndexUsage(q.connectionId, database, object).catch(() => null);
  const unique = report?.indexes.find((i) => i.unique && !i.filter && i.key_columns.length);
  return unique ? asKey(unique.key_columns.map((c) => c.replace(/ DESC$/i, '')), { kind: 'unique', table, index: unique.name }) : null;
}
/** The line under the column table: where the key came from, or that there's none. */
const keyNote = computed<{ text: string; warn: boolean } | null>(() => {
  if (!pairs.value.length) return null;
  const now = keySignature(pairs.value);
  if (!now) return { text: t('dataCompare:query.keyFrom.none'), warn: true };
  const s = keySource.value;
  if (!s || s.key !== now) return null;
  switch (s.kind) {
    case 'primaryKey': return { text: t('dataCompare:query.keyFrom.primaryKey', { table: s.table }), warn: false };
    case 'unique': return { text: t('dataCompare:query.keyFrom.unique', { index: s.index, table: s.table }), warn: false };
    case 'id': return { text: t('dataCompare:query.keyFrom.id', { column: s.column }), warn: false };
    case 'grouped': return { text: t('dataCompare:query.keyFrom.grouped'), warn: false };
    case 'model': return { text: t('dataCompare:query.keyFrom.model'), warn: false };
    case 'tableCompare': return { text: t('dataCompare:query.keyFrom.tableCompare'), warn: false };
    default: return null;
  }
});
/** "Leer columnas": the column table, without comparing (shown like a compare's
 *  first phase, with Cancelar). */
async function onlyColumns(run: string): Promise<null> {
  live.phase = 'columns';
  await readColumns(run);
  return null;
}
const queriesPicked = () => [qLeft.value, qRight.value].every((q) => q.connectionId && q.query.trim());
/** The query compare: the columns read first when a side changed since. */
async function compareQueries(run: string): Promise<DataCompareResult | null> {
  if (columnsStale.value) {
    live.phase = 'columns';
    await readColumns(run);
    live.phase = 'reading';
  }
  const columns = comparedPairs(pairs.value);
  if (!columns.some((c) => c.key)) { error.value = t('dataCompare:query.pickKey'); return null; }
  const got = await dataCompareApi.compareQueries(querySide(qLeft.value), querySide(qRight.value), columns, queryOptions(form.value), run, withEqual.value);
  rightNames.value = got.right_columns;
  return got;
}
/** A compared column's header tooltip: its name on the right, when another. */
const rightNameOf = (j: number) => {
  const r = readOnly.value ? rightNames.value[j] : undefined;
  return r && r !== result.value?.columns[j] ? t('dataCompare:query.rightName', { column: r }) : undefined;
};

/** The databases and tables to choose from, per side. */
function dbsOf(p: Pick): string[] {
  return conns.live[p.connectionId]?.databases ?? [];
}
/** The engine has databases: the picker stays, even before the list arrives
 *  or when the server doesn't list them (a typed name then). */
function hasDatabases(p: Pick): boolean {
  return !!conns.driverOf(p.connectionId)?.databases_label || dbsOf(p).length > 0;
}
const connecting = (p: Pick) => conns.live[p.connectionId]?.status === 'connecting';
// -- the tables a side picks from: a server search, never the whole database --------------
const sideOf = (p: Pick): 'left' | 'right' => (p === left ? 'left' : 'right');
const schemaOf = (id: string) => id.split('\u0001')[0] ?? '';
/** Each side's schema ('': every schema). */
const schemaPick = reactive<Record<'left' | 'right', string>>({ left: schemaOf(left.table), right: schemaOf(right.table) });
/** The kinds a side can compare (the browsable ones). */
function browsableKinds(p: Pick): string[] {
  return conns.driverOf(p.connectionId)?.object_kinds.filter((k) => k.browsable ?? true).map((k) => k.id) ?? [];
}
/** Each side's list on screen: what its picker's box searched, in its schema. */
const pickList = reactive<Record<'left' | 'right', DbObject[]>>({ left: [], right: [] });
/** Each side's chosen table, as its server names it. */
const pickedTable = reactive<Record<'left' | 'right', DbObject | null>>({ left: null, right: null });
/** The side's tables for its picker: the search's, the chosen one kept. */
function tablesOf(p: Pick): DbObject[] {
  const s = sideOf(p);
  const c = pickedTable[s];
  return c && !pickList[s].some((o) => tableId(o) === tableId(c)) ? [c, ...pickList[s]] : pickList[s];
}
const searchSeq = { left: 0, right: 0 };
/** The picker's box says `q`: the side's tables (in its schema) whose name
 *  holds it, a page from the server. */
async function searchTables(p: Pick, q = '') {
  const s = sideOf(p);
  const seq = ++searchSeq[s];
  if (!p.connectionId || !conns.isConnected(p.connectionId)) return;
  const found = await conns.searchObjects(p.connectionId, p.database, q, { schema: schemaPick[s] || null, kinds: browsableKinds(p) });
  if (seq === searchSeq[s]) pickList[s] = found;
}
/** `p.table` looked up on the side's database: kept when it's there (by
 *  name; engines' default schemas count as the same, so dbo.X finds
 *  public.x), let go when it isn't. */
async function resolveTable(p: Pick) {
  const s = sideOf(p);
  if (!p.table) {
    pickedTable[s] = null;
    return;
  }
  if (!p.connectionId || !conns.isConnected(p.connectionId)) return;
  const [schema, name] = p.table.split('\u0001');
  const kinds = browsableKinds(p);
  const exact = await conns.findObject(p.connectionId, p.database, schema || null, name ?? '', kinds);
  const any = exact ?? await conns.findObject(p.connectionId, p.database, null, name ?? '', kinds);
  const o = exact ?? (any && normSchema(any.schema) === normSchema(schema || null) ? any : null);
  if (!o) {
    p.table = '';
    pickedTable[s] = null;
    return;
  }
  pickedTable[s] = o;
  if (tableId(o) !== p.table) p.table = tableId(o);
}
async function prepare(p: Pick) {
  if (!p.connectionId) return;
  if (!(await ensureConnectedOrTell(p.connectionId))) return;
  if (!dbsOf(p).length) await conns.refreshDatabases(p.connectionId).catch(() => {});
  const live = conns.live[p.connectionId];
  if (live && !p.database && !live.databases.length) p.database = live.defaultDatabase;
  // Another connection keeps the database if it has one by that name.
  if (live && live.databases.length && !live.databases.includes(p.database)) p.database = live.defaultDatabase || live.databases[0];
  // Changing the connection or database keeps the chosen table when the
  // new one has it; only a table that isn't there is cleared.
  await Promise.all([
    conns.driverOf(p.connectionId)?.key_search ? null : conns.loadLevel(p.connectionId, p.database),
    searchTables(p, ''),
    resolveTable(p),
  ]);
}
watch(() => [left.connectionId, left.database], () => prepare(left), { immediate: true });
watch(() => [right.connectionId, right.database], () => prepare(right), { immediate: true });

// Same table on the right by default (same schema first).
watch(() => [left.table, right.connectionId, right.database, conns.isConnected(right.connectionId)], async () => {
  if (right.table || !left.table) return;
  if (right.connectionId === left.connectionId && right.database === left.database) return;
  if (!conns.isConnected(right.connectionId)) return;
  const [schema, name] = left.table.split('\u0001');
  const kinds = browsableKinds(right);
  const same = await conns.findObject(right.connectionId, right.database, schema || null, name ?? '', kinds)
    ?? await conns.findObject(right.connectionId, right.database, null, name ?? '', kinds);
  if (same && !right.table) right.table = tableId(same);
});

// -- the schema, picked apart from the table (#92) -----------------------------------
// Engines with many schemas (Databricks' catalog.schema, SQL Server's) list
// hundreds of tables: a side picks its schema first, then one of its tables.
/** A side's schemas (none: the engine has no schemas). */
function schemasOf(p: Pick): string[] {
  const listed = conns.schemas[dbKey(p.connectionId, p.database)];
  const names = listed ? listed.filter((x) => !x.system).map((x) => x.name) : tablesOf(p).map((o) => o.schema ?? '').filter(Boolean);
  return [...new Set(names)].sort((a, b) => a.localeCompare(b));
}
/** The side's tables in its schema. */
function tablesIn(p: Pick) {
  const s = schemaPick[sideOf(p)];
  return s ? tablesOf(p).filter((o) => (o.schema ?? '') === s) : tablesOf(p);
}
/** Another schema: a table that isn't in it is let go, and its tables are
 *  searched. */
function pickSchema(p: Pick, s: string | undefined) {
  schemaPick[sideOf(p)] = s ?? '';
  if (p.table && s && schemaOf(p.table) !== s) p.table = '';
  void searchTables(p, '');
}
for (const p of [left, right]) {
  watch(() => p.table, (id) => {
    const s = sideOf(p);
    // A table chosen (or matched on the right) brings its schema.
    if (id) schemaPick[s] = schemaOf(id);
    const hit = id ? tablesOf(p).find((o) => tableId(o) === id) : null;
    if (hit) pickedTable[s] = hit;
    else void resolveTable(p);
  });
  // Another connection or database without that schema: every schema.
  watch(() => conns.schemas[dbKey(p.connectionId, p.database)], () => {
    const s = schemaPick[sideOf(p)];
    if (s && !schemasOf(p).includes(s)) {
      schemaPick[sideOf(p)] = '';
      void searchTables(p, '');
    }
  });
}

function side(p: Pick): DataSide | null {
  const o = pickedTable[sideOf(p)];
  return o && tableId(o) === p.table ? { connection_id: p.connectionId, database: p.database, object: { kind: o.kind, schema: o.schema, name: o.name } } : null;
}

// -- not the same table on both sides ------------------------------------------------
// Two tables with the same name in different schemas (dbo.X against sos.X)
// look alike in the pickers, and syncing them overwrites the wrong table.
// Engines' default schemas count as the same (dbo against public is fine).
const DEFAULT_SCHEMAS = new Set(['dbo', 'public', 'main']);
const normSchema = (s: string | null) => (!s || DEFAULT_SCHEMAS.has(s.toLowerCase()) ? '' : s.toLowerCase());
const qualified = (o: ObjectRef) => (o.schema ? `${o.schema}.${o.name}` : o.name);
const mismatch = computed<{ kind: 'name' | 'schema'; left: string; right: string } | null>(() => {
  const l = side(left);
  const r = side(right);
  if (!l || !r) return null;
  const names = { left: qualified(l.object), right: qualified(r.object) };
  if (l.object.name.toLowerCase() !== r.object.name.toLowerCase()) return { kind: 'name', ...names };
  if (normSchema(l.object.schema) !== normSchema(r.object.schema)) return { kind: 'schema', ...names };
  return null;
});
const mismatchText = computed(() => (mismatch.value ? t(`dataCompare:mismatch.${mismatch.value.kind}`, { left: mismatch.value.left, right: mismatch.value.right }) : ''));

const running = ref(false);
const result = ref<DataCompareResult | null>(null);
const error = ref<string | null>(null);
const view = ref<RowKind>('changed');
/** The list on screen when it's one of the differences (the equal rows have
 *  no arrows and no script). */
const diffView = computed<Kind | null>(() => (view.value === 'equal' ? null : view.value));
const key = ref<string[]>(props.tab.picks?.key ?? []);
/** List the equal rows too, not only count them (issue #115). */
const withEqual = ref(props.tab.picks?.equal ?? false);
/** The last result listed its equal rows. */
const equalListed = computed(() => !!result.value?.equal_limit);
const tabs = useTabsStore();
/** What a result compared: the tables of both sides, or the queries. */
const picked = () => (mode.value === 'queries'
  ? ['queries', sideSignature(qLeft.value), sideSignature(qRight.value)]
  : [left.connectionId, left.database, left.table, right.connectionId, right.database, right.table]).join('\u0001');
// A result belongs to the tables it compared: picking another table (or
// connection, or database) on either side drops it, and with it its
// columns, which the key list offered instead of the new table's (#92).
watch(picked, () => {
  result.value = null;
  error.value = null;
  cancelled.value = false;
});
const savePicks = () => tabs.setPicks(props.tab.id, {
  left: { ...left }, right: { ...right }, key: [...key.value],
  mode: mode.value, queries: { left: { ...qLeft.value }, right: { ...qRight.value } }, equal: withEqual.value,
});
// A query being typed is saved once it settles, not at every key.
let saveTimer: ReturnType<typeof setTimeout> | null = null;
watch(
  () => [left.connectionId, left.database, left.table, right.connectionId, right.database, right.table, key.value.join('\u0001'), mode.value, sideSignature(qLeft.value), sideSignature(qRight.value), withEqual.value],
  () => {
    if (saveTimer) clearTimeout(saveTimer);
    saveTimer = setTimeout(() => { saveTimer = null; savePicks(); }, 400);
  },
);
onBeforeUnmount(() => { if (saveTimer) { clearTimeout(saveTimer); savePicks(); } });

/** The left table's columns, to choose the key before comparing (a table
 *  without a primary key needs one). */
const leftColumnInfo = computed(() => {
  const o = pickedTable.left;
  if (!o || tableId(o) !== left.table) return [];
  return conns.columns[objKey(left.connectionId, left.database, o.schema, o.name)]?.items ?? [];
});
const leftColumns = computed(() => leftColumnInfo.value.map((c) => c.name));
/** The left table's columns are known and none is a primary key: a key has to be chosen. */
const needsKey = computed(() => leftColumnInfo.value.length > 0 && !leftColumnInfo.value.some((c) => c.primary_key));
watch(() => [left.connectionId, left.database, left.table], () => { key.value = []; });
// Load its columns once the table is found.
watch(() => [left.connectionId, left.database, left.table, pickedTable.left], () => {
  const o = pickedTable.left;
  if (o && tableId(o) === left.table) conns.loadColumns(left.connectionId, left.database, o);
}, { immediate: true });

/** The compare running now (whole tables, so it can take a while): its id,
 *  the rows read on each side and the phase (`data-compare-progress`), and
 *  when it started. */
const live = reactive({
  run: '',
  left: 0,
  right: 0,
  /** `columns`: a query compare reads its results' columns first. */
  phase: 'reading' as DataCompareProgress['phase'] | 'columns',
  differences: 0,
  started: 0,
  cancelling: false,
});
const now = ref(Date.now());
const cancelled = ref(false);
const elapsed = computed(() => formatElapsed(Math.max(0, now.value - live.started)));
const phaseText = computed(() => (live.phase === 'columns'
  ? t('dataCompare:query.readingColumns')
  : readOnly.value && live.phase === 'reading'
    ? t('dataCompare:query.reading')
    : t(`dataCompare:progress.${live.phase === 'loading_differences' ? 'loadingDifferences' : live.phase === 'loading_equal' ? 'loadingEqual' : live.phase}`)));

/** Compares (`columns`: in a query compare, only reads the columns of the results). */
async function compare(columns = false) {
  if (running.value) return;
  let work: (run: string) => Promise<DataCompareResult | null>;
  if (readOnly.value) {
    if (!queriesPicked()) { ElMessage.warning(t('dataCompare:query.pickBoth')); return; }
    work = columns ? onlyColumns : compareQueries;
  } else {
    const l = side(left);
    const r = side(right);
    if (!l || !r) { ElMessage.warning(t('dataCompare:pickBoth')); return; }
    work = (run) => dataCompareApi.compare(l, r, key.value, run, withEqual.value);
  }
  running.value = true;
  error.value = null;
  cancelled.value = false;
  explanation.value = null;
  aiNote.value = '';
  const run = crypto.randomUUID();
  Object.assign(live, { run, left: 0, right: 0, phase: 'reading', differences: 0, started: Date.now(), cancelling: false });
  now.value = Date.now();
  const clock = setInterval(() => { now.value = Date.now(); }, 1000);
  const unlisten = await listen<DataCompareProgress>('data-compare-progress', ({ payload: p }) => {
    if (p.run !== live.run) return;
    live[p.side] = p.rows;
    live.phase = p.phase;
    live.differences = p.differences;
  }).catch(() => null);
  const asked = picked();
  try {
    const got = await work(run);
    // The tables (or queries) changed while it ran: it isn't theirs.
    if (!got || picked() !== asked) return;
    result.value = got;
    if (!readOnly.value) key.value = got.key;
    view.value = got.counts.changed ? 'changed' : got.counts.only_left ? 'only_left' : got.counts.only_right || !got.equal_limit ? 'only_right' : 'equal';
  } catch (e) {
    if (errorKind(e) === 'cancelled') cancelled.value = true;
    else error.value = errorMessage(e);
    result.value = null;
  } finally {
    clearInterval(clock);
    unlisten?.();
    live.run = '';
    running.value = false;
  }
}
/** A compare's runs: its own, and (a query compare) its reads of the columns. */
const runsOf = (run: string) => [run, `${run}:left`, `${run}:right`];
/** Cancelar while comparing: both reads and the work on disk stop. */
function cancelCompare() {
  if (!live.run || live.cancelling) return;
  live.cancelling = true;
  for (const r of runsOf(live.run)) dataCompareApi.cancel(r).catch(() => {});
}
// Closing the tab stops a compare still running: nobody would see it.
onBeforeUnmount(() => {
  if (live.run) for (const r of runsOf(live.run)) dataCompareApi.cancel(r).catch(() => {});
});

const fmtN = (n: number) => n.toLocaleString(locale());
/** Each compared column's vectors, as the backend says them (`vectors`: a
 *  table's catalog types on its engine, a query's result marks, the left's
 *  else the right's; else an array of floats that holds vectors on its
 *  engine, such as BigQuery's `ARRAY<FLOAT64>`, as the results grid shows). */
const vecMetas = computed<(VectorMeta | null)[]>(() => {
  const r = result.value;
  return (r?.columns ?? []).map((_, j) => r?.vectors?.[j] ?? null);
});
/** Vector cells as shown, worked out once per row and column (a changed
 *  row's two vectors are read whole to find where they part). */
let vecCache = new WeakMap<Cell[], Map<number, VectorPreview | null>>();
let diffCache = new WeakMap<Cell[], Map<number, VectorDiff | null>>();
watch(vecMetas, () => { vecCache = new WeakMap(); diffCache = new WeakMap(); });
/** Column `j`'s vector in `row` as its first numbers and dims; null: not one. */
function vecOf(row: Cell[], j: number): VectorPreview | null {
  const meta = vecMetas.value[j];
  if (!meta) return null;
  let byCol = vecCache.get(row);
  if (!byCol) vecCache.set(row, (byCol = new Map()));
  if (!byCol.has(j)) byCol.set(j, vectorPreview(row[j] ?? null, meta));
  return byCol.get(j)!;
}
/** A changed row's two vectors in column `j`, from where they part (the
 *  usual preview could read the same on both sides). */
function diffOf(r: DataRow, j: number): VectorDiff | null {
  const meta = vecMetas.value[j];
  if (!meta || meta.sparse || !r.right) return null;
  let byCol = diffCache.get(r.left);
  if (!byCol) diffCache.set(r.left, (byCol = new Map()));
  if (!byCol.has(j)) byCol.set(j, vectorDiffPreview(r.left[j], r.right[j]));
  return byCol.get(j)!;
}
/** A side of a changed cell: its side, and for vectors where they part. */
function sideTitle(r: DataRow, j: number, side: 'left' | 'right'): string {
  const d = diffOf(r, j);
  const label = t(`dataCompare:${side}`);
  return d ? t('vectors:compare.firstDiff', { side: label, position: d.at + 1, dims: d[side].dims }) : label;
}
/** A cell as text (vectors show through VectorValue). */
function show(v: Cell): string {
  if (v === null) return 'NULL';
  return typeof v === 'string' ? v : String(v);
}
/** Double-click on a cell: its whole value in the viewer (a vector with its dims, norm…). */
const viewer = ref<{ title: string; value: Cell; vector: VectorMeta | null } | null>(null);
function openCell(j: number, v: Cell, side?: 'left' | 'right') {
  const column = result.value?.columns[j] ?? '';
  viewer.value = { title: side ? `${column} · ${t(`dataCompare:${side}`)}` : column, value: v, vector: vecMetas.value[j] ?? null };
}
// -- order and filters: over all the rows of a kind, not only those shown -------
const sort = ref<SortKey[]>([]);
const filters = ref<Record<string, ColumnFilter>>({});
/** Changed rows only: columns that have to differ in the row. */
const changedIn = ref<string[]>([]);
const queried = ref<DataRows | null>(null);
const filtering = computed(() => Object.keys(filters.value).length > 0 || (view.value === 'changed' && changedIn.value.length > 0));
let lastAsk = 0;
async function reload() {
  const r = result.value;
  const mine = ++lastAsk;
  if (!r || (!sort.value.length && !filtering.value)) { queried.value = null; return; }
  try {
    const got = await dataCompareApi.rows(r.id, view.value, sort.value, Object.values(filters.value), view.value === 'changed' ? changedIn.value : []);
    if (mine === lastAsk) queried.value = got;
  } catch (e) {
    if (mine === lastAsk) ElMessage.error(errorMessage(e));
  }
}
// Another kind's rows aren't these: not even for the moment the answer takes.
watch(view, () => { queried.value = null; });
watch(() => result.value?.id, () => {
  const has = (c: string) => !!result.value?.columns.includes(c);
  sort.value = sort.value.filter((k) => has(k.column));
  filters.value = Object.fromEntries(Object.entries(filters.value).filter(([c]) => has(c)));
  changedIn.value = changedIn.value.filter(has);
  queried.value = null;
});
watch([() => result.value?.id, view, sort, filters, changedIn], reload);
/** The rows on screen: the first ones the comparison brought, or those asked for. */
const shown = computed<DataRow[]>(() => {
  const r = result.value;
  if (!r) return [];
  if (queried.value) return queried.value.rows;
  if (view.value === 'changed') return r.changed.map((c, index) => ({ index, left: c.left, right: c.right, diff: c.diff }));
  const rows = view.value === 'equal' ? r.equal ?? [] : view.value === 'only_left' ? r.only_left : r.only_right;
  return rows.map((left, index) => ({ index, left, right: null, diff: [] }));
});
const shownNote = computed(() => {
  const r = result.value;
  if (!r) return '';
  const total = queried.value ? queried.value.total : listedOf(view.value);
  if (filtering.value) return shown.value.length ? t('dataCompare:filteredCount', { shown: fmtN(shown.value.length), total: fmtN(total) }) : '';
  return total > shown.value.length ? t('dataCompare:showingFirst', { shown: fmtN(shown.value.length), total: fmtN(total) }) : '';
});
const sortOf = (c: string) => sort.value.find((k) => k.column === c) ?? null;
const sortPlace = (c: string) => sort.value.findIndex((k) => k.column === c) + 1;
function sortClick(e: MouseEvent, c: string) {
  sort.value = nextSort(sort.value, c, e.shiftKey);
}
/** The filter panel of a column (the three dots on its header). */
const menu = ref<{ column: string; index: number; x: number; y: number; op: FilterOp; value: string; changed: boolean } | null>(null);
/** A vector column filters as text here: the compare's own store holds its text. */
const kindOf = (j: number) => {
  if (vecMetas.value[j]) return 'text';
  const k = columnKind(result.value?.types?.[j] ?? '', shown.value[0]?.left[j] ?? null);
  return k === 'vector' ? 'text' : k;
};
/** What a filter offers for a column: the data grid's, except what only a query can do. */
const opsOf = (j: number) => menuFor(kindOf(j))
  .filter((e) => e.op && !['in', 'not_in', 'sql', 'sql_right'].includes(e.op))
  .map((e) => ({ op: e.op as FilterOp, label: e.label.replace(/…$/, ''), value: e.ask === 'value' }));
const menuOps = computed(() => (menu.value ? opsOf(menu.value.index) : []));
const menuNeedsValue = computed(() => !!menuOps.value.find((o) => o.op === menu.value?.op)?.value);
function closeMenu() { menu.value = null; }
function openMenu(e: MouseEvent, j: number) {
  const r = result.value;
  if (!r) return;
  const column = r.columns[j];
  const box = (e.currentTarget as HTMLElement).getBoundingClientRect();
  const current = filters.value[column];
  const kind = kindOf(j);
  menu.value = {
    column,
    index: j,
    x: Math.max(8, Math.min(box.left, window.innerWidth - 300)),
    y: box.bottom + 4,
    op: current?.op ?? (kind === 'text' ? 'contains' : kind === 'bool' ? 'is_true' : 'eq'),
    value: current?.values[0] == null ? '' : String(current.values[0]),
    changed: changedIn.value.includes(column),
  };
}
window.addEventListener('mousedown', closeMenu);
onBeforeUnmount(() => window.removeEventListener('mousedown', closeMenu));
function applyMenu() {
  const m = menu.value;
  if (!m) return;
  const next = { ...filters.value };
  const typed = m.value.trim();
  if (menuNeedsValue.value && !typed) {
    delete next[m.column];
  } else {
    const number = kindOf(m.index) === 'number' && typed !== '' && !Number.isNaN(Number(typed));
    next[m.column] = { column: m.column, op: m.op, values: menuNeedsValue.value ? [number ? Number(typed) : typed] : [] };
  }
  filters.value = next;
  changedIn.value = m.changed ? [...new Set([...changedIn.value, m.column])] : changedIn.value.filter((c) => c !== m.column);
  closeMenu();
}
function clearMenu() {
  const m = menu.value;
  if (!m) return;
  removeFilter(m.column);
  changedIn.value = changedIn.value.filter((c) => c !== m.column);
  closeMenu();
}
function menuSort(descending: boolean) {
  const m = menu.value;
  if (!m) return;
  const cur = sortOf(m.column);
  sort.value = cur && cur.descending === descending ? [] : [{ column: m.column, descending }];
  closeMenu();
}
function removeFilter(c: string) {
  const next = { ...filters.value };
  delete next[c];
  filters.value = next;
}
function clearFilters() {
  filters.value = {};
  changedIn.value = [];
}
/** The filters in force, each with how to take it off. */
const chips = computed(() => {
  const r = result.value;
  if (!r) return [];
  const labelOf = (f: ColumnFilter) => {
    const j = r.columns.indexOf(f.column);
    const op = opsOf(j).find((o) => o.op === f.op)?.label ?? f.op;
    return `${f.column}: ${op}${f.values.length ? ` ${f.values[0]}` : ''}`;
  };
  return [
    ...Object.values(filters.value).map((f) => ({ key: `f:${f.column}`, label: labelOf(f), remove: () => removeFilter(f.column) })),
    ...(view.value === 'changed' ? changedIn.value : []).map((c) => ({
      key: `c:${c}`,
      label: t('dataCompare:changedChip', { column: c }),
      remove: () => { changedIn.value = changedIn.value.filter((x) => x !== c); },
    })),
  ];
});

// -- what goes where: arrows per row, as in the schema compare ------------------

type Kind = 'changed' | 'only_left' | 'only_right';
/** Rows of a kind the screen and the script have: all of them unless more
 *  than `diff_limit` differ. The equal rows: those listed. */
function listedOf(kind: RowKind): number {
  const r = result.value;
  if (!r) return 0;
  if (kind === 'equal') return r.listed?.equal ?? r.equal?.length ?? 0;
  return r.listed?.[kind] ?? r.counts[kind];
}
/** The equal rows are more than were listed. */
const equalCut = computed(() => equalListed.value && listedOf('equal') < (result.value?.counts.same ?? 0));
/** Every differing row of the whole tables. */
const totalDiffs = computed(() => {
  const c = result.value?.counts;
  return c ? c.changed + c.only_left + c.only_right : 0;
});
/** Per kind: the direction of every row, and the rows set apart from it
 *  (by index, including rows past the ones shown). The maps are plain, read
 *  through `marks`: "all" with a filter can set hundreds of thousands. */
const choices = reactive<Record<Kind, { all: Dir; rows: Map<number, Dir> }>>({
  changed: { all: 'none', rows: markRaw(new Map()) },
  only_left: { all: 'none', rows: markRaw(new Map()) },
  only_right: { all: 'none', rows: markRaw(new Map()) },
});
const marks = ref(0);
function resetChoices() {
  for (const k of ['changed', 'only_left', 'only_right'] as Kind[]) {
    choices[k].all = 'none';
    choices[k].rows = markRaw(new Map());
  }
  marks.value++;
}
watch(() => result.value?.id, resetChoices);
function dirOf(kind: Kind, i: number): Dir {
  void marks.value;
  return choices[kind].rows.get(i) ?? choices[kind].all;
}
/** A click on an arrow sends the row that way; a second click leaves it alone. */
function toggle(kind: Kind, i: number, d: Dir) {
  const c = choices[kind];
  const next = dirOf(kind, i) === d ? 'none' : d;
  if (next === c.all) c.rows.delete(i);
  else c.rows.set(i, next);
  marks.value++;
}
/** Every row of a kind (also those not shown) one way; with a filter, only
 *  the rows that pass it. */
function setAll(kind: Kind, d: Dir) {
  const c = choices[kind];
  if (filtering.value && queried.value && kind === view.value) {
    for (const i of queried.value.indices) {
      if (d === c.all) c.rows.delete(i);
      else c.rows.set(i, d);
    }
  } else {
    c.all = d;
    c.rows = markRaw(new Map());
  }
  marks.value++;
}
const allIs = (kind: Kind, d: Dir) => { void marks.value; return !filtering.value && choices[kind].all === d && !choices[kind].rows.size; };
/** How many rows of a kind will change. */
function chosen(kind: Kind): number {
  const r = result.value;
  if (!r) return 0;
  void marks.value;
  const c = choices[kind];
  let n = c.all !== 'none' ? listedOf(kind) : 0;
  for (const d of c.rows.values()) {
    if (d === c.all) continue;
    if (c.all !== 'none') n--;
    if (d !== 'none') n++;
  }
  return n;
}
const totalChosen = computed(() => chosen('changed') + chosen('only_left') + chosen('only_right'));
/** What an arrow does on a row of this kind, for its tooltip. */
function arrowTip(kind: Kind, d: 'left' | 'right') {
  const what = kind === 'changed' ? 'update' : (kind === 'only_left') === (d === 'right') ? 'insert' : 'delete';
  return t(`dataCompare:arrow.${what}.${d}`);
}
/** "Make the right (left) match": changed and missing rows that way.
 *  Deleting is never picked for you: those rows are chosen one by one or
 *  with "all" in their own view. */
function matchSide(d: 'left' | 'right') {
  setAll('changed', d);
  setAll(d === 'right' ? 'only_left' : 'only_right', d);
}

// -- "Pasar a consultas" (issue #118): the same compare as two queries, each the
// query that reads its table whole in that engine's language, to narrow
// (a WHERE…) and compare again. Read-only, as every query compare. ----------------
const turning = ref(false);
async function toQueries() {
  const l = side(left);
  const r = side(right);
  if (!l || !r) { ElMessage.warning(t('dataCompare:pickBoth')); return; }
  if ([qLeft.value, qRight.value].some((q) => q.query.trim())) {
    try {
      await confirmBox(t('dataCompare:toQueries.replace'), t('dataCompare:toQueries.button'), {
        type: 'warning', confirmButtonText: t('dataCompare:toQueries.replaceOk'), cancelButtonText: t('common:cancel'),
      });
    } catch { return; }
  }
  turning.value = true;
  try {
    const [lq, rq] = await Promise.all([l, r].map((s) => api.browseQuery(s.connection_id, s.database, s.object, WHOLE_ROWS)));
    qLeft.value = { connectionId: l.connection_id, database: l.database, query: wholeQuery(lq) };
    qRight.value = { connectionId: r.connection_id, database: r.database, query: wholeQuery(rq) };
  } catch (e) {
    ElMessage.error(errorMessage(e));
    return;
  } finally {
    turning.value = false;
  }
  // The key the tables were compared by (or will be: the chosen one, else the primary key).
  tableKey.value = result.value?.key.length ? [...result.value.key]
    : key.value.length ? [...key.value]
      : leftColumnInfo.value.filter((c) => c.primary_key).map((c) => c.name);
  pairs.value = [];
  mode.value = 'queries';
  ElMessage.info({ message: t('dataCompare:toQueries.done'), duration: 6000 });
}

// -- export (issue #124): the list on screen, all of it, with its filters and order,
// in any of the result export's formats. ------------------------------------------
const exporting = ref<CompareExport | null>(null);
/** A list's name, as its button says it. */
function listName(kind: RowKind): string {
  return t(kind === 'changed' ? 'dataCompare:changed' : kind === 'only_left' ? 'dataCompare:onlyLeft' : kind === 'only_right' ? 'dataCompare:onlyRight' : 'dataCompare:same');
}
/** Rows the list on screen exports: those that pass its filters. */
const exportRows = computed(() => (queried.value ? queried.value.total : listedOf(view.value)));
function openExport() {
  const r = result.value;
  if (!r || !exportRows.value) return;
  const kind = view.value;
  const partial = kind === 'equal'
    ? (equalCut.value ? t('dataCompare:export.partialEqual', { total: fmtN(r.counts.same), limit: fmtN(listedOf('equal')) }) : '')
    : (r.diff_truncated ? t('dataCompare:export.partialDiff', { total: fmtN(totalDiffs.value), limit: fmtN(r.diff_limit) }) : '');
  // What the screen shows now, kept for the export even if it changes meanwhile.
  const ask = { sort: [...sort.value], filters: Object.values(filters.value), changedIn: kind === 'changed' ? [...changedIn.value] : [] };
  const labels = { left: t('dataCompare:left'), right: t('dataCompare:right'), differs: t('dataCompare:export.differs') };
  exporting.value = {
    rows: exportRows.value,
    list: listName(kind),
    partial,
    run: (path, options) => dataCompareApi.export(r.id, kind, ask.sort, ask.filters, ask.changedIn, path, options, labels),
  };
}
/** The file's name: the table (or "Datos") and the list. */
const exportTitle = computed(() => `${(!readOnly.value && tableName()) || t('dataCompare:tab')} - ${exporting.value?.list ?? ''}`);
/** SQL exports quote names as the left side's engine does. */
const exportDialect = computed(() => conns.driverOf(readOnly.value ? qLeft.value.connectionId : left.connectionId)?.dialect ?? '');

// -- the scripts -----------------------------------------------------------------

const sync = reactive({ open: false, tab: '' });
const scripts = ref<DataScript[]>([]);
const scriptError = ref<string | null>(null);
const building = ref(false);
const applying = ref(false);
function pickOf(kind: Kind): { all: Dir; rows: [number, Dir][] } {
  return { all: choices[kind].all, rows: [...choices[kind].rows.entries()] };
}
/** The build's task, while it runs (there's no backend cancel for it: it
 *  only reads the compare kept in memory, so it's short). */
let buildTaskHandle: TaskHandle | null = null;
/** The last build that ended well: "Ver detalle" reopens its scripts until
 *  another build or a run replaces them. */
let builtTaskHandle: TaskHandle | null = null;
async function openSync() {
  const res = result.value;
  if (!res) return;
  sync.open = true;
  // A run in progress keeps its scripts, and a build in progress fills them: the dialog shows it.
  if (applying.value || building.value) return;
  building.value = true;
  scripts.value = [];
  scriptError.value = null;
  stale.value = null;
  builtTaskHandle?.setReopen(undefined);
  builtTaskHandle = null;
  const task = track(startTask<DataScript[]>({
    kind: 'data-script',
    title: t('tasks:dataCompare.buildTitle', { table: tableName() }),
    connectionId: left.connectionId,
    database: left.database,
    reopen: reopenSync,
  }));
  buildTaskHandle = task;
  task.progress({ phase: t('tasks:dataCompare.buildPhase') });
  let ok = false;
  try {
    const built = await dataCompareApi.scripts(res.id, { changed: pickOf('changed'), only_left: pickOf('only_left'), only_right: pickOf('only_right') });
    const changing = built.filter((s) => s.script.trim());
    task.finish(built, changing.length
      ? changing.map((s) => `${sideName(s.side)}: ${summaryOf(s)}`).join(' · ')
      : t('dataCompare:noChanges'));
    // A compare reloaded meanwhile: these scripts belong to the old one.
    if (!alive || result.value?.id !== res.id) return;
    scripts.value = built;
    sync.tab = built[0]?.side ?? '';
    ok = true;
  } catch (e) {
    task.fail(e);
    if (alive) scriptError.value = errorMessage(e);
  } finally {
    building.value = false;
    buildTaskHandle = null;
    if (ok) builtTaskHandle = task;
    else task.setReopen(undefined);
  }
}
const tableName = () => (left.table.split('\u0001')[1] ?? '') || (right.table.split('\u0001')[1] ?? '');
function sideName(side: 'left' | 'right') {
  const p = side === 'right' ? right : left;
  return `${conns.byId(p.connectionId)?.name ?? ''} · ${p.table.split('\u0001')[1] ?? ''}`;
}
/** "1 inserción, 3 actualizaciones y 2 borrados" (only what the script does). */
function summaryOf(sc: DataScript) {
  const parts = ([['insert', sc.inserts], ['update', sc.updates], ['delete', sc.deletes]] as const)
    .filter(([, n]) => n > 0)
    .map(([k, n]) => t(`dataCompare:count.${k}`, { count: n, n: fmtN(n) }));
  return listOf(parts);
}
const currentScript = computed(() => scripts.value.find((s) => s.side === sync.tab) ?? null);
async function copyScript() {
  if (!currentScript.value) return;
  await navigator.clipboard.writeText(currentScript.value.script);
  ElMessage.success(t('dataCompare:copied'));
}
async function openInQuery() {
  const s = currentScript.value;
  if (!s) return;
  await newQuery(s.connection_id, s.database, s.script, t('dataCompare:scriptName'));
}
// The run is a task (stores/tasks.ts): "Seguir en segundo plano" closes the
// dialog and the run goes on; closing the tab doesn't stop it either (its
// sessions are its own, not the tab's). The Tareas panel cancels it and,
// while this view lives, reopens this dialog.
const tasks = useTasksStore();
/** Every task this view started: when it unmounts, their "Ver detalle"
 *  falls back to the panel's own and the running ones notify at the end. */
const started = new Set<TaskHandle<unknown>>();
function track<R>(task: TaskHandle<R>): TaskHandle<R> {
  started.add(task as TaskHandle<unknown>);
  return task;
}
const isRunning = (task: TaskHandle<unknown> | null) => !!task && tasks.byId(task.id)?.state === 'running';
let runTaskHandle: TaskHandle | null = null;
/** The run's task id, reactive (for the footer's "Cancelando…"). */
const runTaskId = ref<string | null>(null);
const cancelling = computed(() => !!runTaskId.value && !!tasks.byId(runTaskId.value)?.cancelling);
/** These scripts can't run again until rebuilt: 'stopped' when a run
 *  stopped partway (cancel or error; the data may have changed), 'applied'
 *  once they ran (running them again would apply them twice). */
const stale = ref<'stopped' | 'applied' | null>(null);
let alive = true;
onBeforeUnmount(() => {
  alive = false;
  for (const task of started) {
    // Without the view, "Ver detalle" shows the panel's own log…
    task.setReopen(undefined);
    // …and what's still running tells when it ends.
    if (isRunning(task)) task.background();
  }
  started.clear();
});
function reopenSync() {
  tabs.activate(props.tab.id);
  sync.open = true;
}
/** Closing the dialog while it runs (or builds) sends it to the background. */
watch(() => sync.open, (open) => {
  if (open) return;
  if (applying.value && isRunning(runTaskHandle)) runTaskHandle!.background();
  if (building.value && isRunning(buildTaskHandle)) buildTaskHandle!.background();
});
function toBackground() {
  runTaskHandle?.background();
  buildTaskHandle?.background();
  sync.open = false;
}
function cancelRun() {
  if (runTaskHandle) tasks.cancel(runTaskHandle.id);
}

/** `data_compare_script` also says how many statements each script has (the
 *  units its run reports as they end); typed here until api/dataCompare.ts
 *  carries it. */
const statementsOf = (s: DataScript) => Math.max(1, s.statements ?? 1);
/** The side runs inside one transaction (the engine has manual ones). */
const atomicOf = (s: DataScript) => s.atomic === true;

/** Runs every script, one side after the other; stops at the first error. */
async function apply() {
  if (!scripts.value.length || applying.value || building.value || stale.value) return;
  if (mismatch.value) {
    try {
      await confirmBox(mismatchText.value, t('dataCompare:mismatch.title'), {
        confirmButtonText: t('dataCompare:mismatch.runAnyway'), cancelButtonText: t('common:cancel'), type: 'warning',
      });
    } catch {
      return;
    }
  }
  const toRun = scripts.value.filter((s) => s.script.trim());
  const first = toRun[0];
  if (!first) return;
  const table = tableName();
  let session: string | null = null;
  trackFeature('data_sync');
  const task = startTask({
    kind: 'data-sync',
    title: t('tasks:dataSync.title', { table, where: toRun.map((s) => sideName(s.side)).join(' / ') }),
    connectionId: first.connection_id,
    database: first.database,
    cancel: () => (session ? api.cancelQuery(session) : undefined),
    reopen: reopenSync,
  });
  track(task);
  builtTaskHandle?.setReopen(undefined);
  builtTaskHandle = null;
  runTaskHandle = task;
  runTaskId.value = task.id;
  // Progress in statements across every side: each side's run reports its
  // statements as they end (query-progress, as in the editor) where the
  // engine allows; the others advance when their side ends.
  const total = toRun.reduce((n, s) => n + statementsOf(s), 0);
  task.progress({ done: 0, total, unit: t('tasks:dataSync.unit') });
  /** Statements of the sides already run, the running side's, and its session. */
  let base = 0;
  let sideTotal = 0;
  let liveSession: string | null = null;
  // At most one update every 200 ms: a side can end thousands of statements.
  let shown = 0;
  let lastShown = 0;
  let pending: ReturnType<typeof setTimeout> | null = null;
  const flush = () => {
    if (pending) clearTimeout(pending);
    pending = null;
    lastShown = Date.now();
    task.progress({ done: shown });
  };
  const report = (done: number, now = false) => {
    shown = Math.max(shown, Math.min(done, total));
    if (now) flush();
    else pending ??= setTimeout(flush, Math.max(0, lastShown + 200 - Date.now()));
  };
  applying.value = true;
  scriptError.value = null;
  /** The sides whose script ran to the end. */
  const applied: DataScript[] = [];
  /** What already changed, for the task's summary: one side may be applied
   *  and the other not, and the Tareas panel has to say so. */
  const appliedText = (stoppedOn?: DataScript) => [
    applied.length
      ? t('tasks:dataSync.applied', { sides: applied.map((s) => `${sideName(s.side)}: ${summaryOf(s)}`).join(' · ') })
      : t('tasks:dataSync.nothingApplied'),
    ...(stoppedOn ? [t('tasks:dataSync.stoppedOn', { side: sideName(stoppedOn.side) })] : []),
  ].join('. ');
  /** Stopped partway: the data may no longer match the scripts. They can't
   *  run again (that would apply some changes twice) and the compare reloads. */
  const stopped = async (how: 'cancel' | 'error', stoppedOn?: DataScript, error?: string) => {
    stale.value = 'stopped';
    task.setReopen(undefined);
    const summary = appliedText(stoppedOn);
    task.log(summary, how === 'error' ? 'error' : 'info');
    if (how === 'cancel') task.cancelled(summary);
    else task.fail(`${error ?? ''} ${summary}.`.trim());
    if (alive) await compare();
  };
  try {
    await task.listen<QueryProgress>('query-progress', ({ payload: p }) => {
      if (p.session_id !== liveSession) return;
      // `total` is 0 when the driver splits the script itself: then it's
      // the count from data_compare_script (the same cut).
      const n = p.total > 0 ? Math.round(((p.statement + 1) * sideTotal) / p.total) : p.statement + 1;
      report(base + Math.min(n, sideTotal));
    });
    for (const s of toRun) {
      // Cancelar between two sides: the next one doesn't start.
      if (task.isCancelling) { await stopped('cancel'); return; }
      const sessionId = `dsync:${s.side}:${Date.now()}`;
      session = sessionId;
      liveSession = sessionId;
      sideTotal = statementsOf(s);
      task.progress({ phase: t('tasks:dataSync.phase', { side: sideName(s.side), parts: summaryOf(s) }) });
      task.log(t('tasks:dataSync.phase', { side: sideName(s.side), parts: summaryOf(s) }));
      // The backend only sees a cancel once the session is connected and the
      // script has started (it clears earlier ones), so a Cancelar pressed
      // while connecting would be lost: keep sending it until the script ends.
      const retry = setInterval(() => { if (task.isCancelling) api.cancelQuery(sessionId).catch(() => {}); }, 500);
      let failure: string | null = null;
      const atomic = atomicOf(s);
      /** The side may hold part of its changes: false once its transaction
       *  is known to be rolled back (or never opened). */
      let partial = !atomic;
      try {
        // Where the engine has manual transactions, as the editor runs it
        // ('auto': statement by statement, with progress events) inside one
        // transaction that commits only when every statement ran: a failure
        // or a cancel leaves the side as it was. Elsewhere, the whole script
        // in one call ('whole'), as before: the engine's own atomicity (a
        // multi-statement text is one implicit transaction on some) stays.
        // Stops at the first error. The script is generated (every
        // UPDATE/DELETE goes by key), so no WHERE check.
        const o = await api.executeQuery({
          sessionId, connectionId: s.connection_id, database: s.database, sql: s.script, maxRows: 10, record: true,
          ...(atomic
            ? { mode: 'auto' as const, autocommit: false, continueOnError: false, confirmedUnsafe: true }
            : { mode: 'whole' as const }),
        });
        clearInterval(retry);
        if (o.error) failure = tb(o.error);
        else if (atomic && task.isCancelling) failure = '';
        else if (atomic) {
          // A commit that fails is an error of the side; whether anything
          // stayed is then unknown.
          // Past this point Cancelar must not reach the session: a cancel
          // that interrupts the COMMIT would leave its outcome unknown. A
          // cancel now stops before the next side instead.
          session = null;
          partial = true;
          await api.commitTab(sessionId);
          partial = false;
        }
      } catch (e) {
        failure = errorMessage(e);
      } finally {
        clearInterval(retry);
        session = null;
        liveSession = null;
        if (failure !== null && atomic) {
          // Closing the session would roll it back too; this says so first.
          await api.rollbackTab(sessionId).catch(() => {});
        }
        api.closeSession(sessionId).catch(() => {});
      }
      if (failure !== null) {
        const stoppedOn = partial ? s : undefined;
        if (task.isCancelling) { await stopped('cancel', stoppedOn); return; }
        sync.tab = s.side;
        scriptError.value = t('dataCompare:failedOn', { side: sideName(s.side), error: failure });
        task.log(scriptError.value, 'error');
        await stopped('error', stoppedOn, scriptError.value);
        return;
      }
      applied.push(s);
      base += sideTotal;
      report(base, true);
    }
    // A cancel that arrived after the last script ended changed nothing: it's applied.
    if (task.isCancelling) task.log(t('tasks:dataSync.lateCancel'));
    // In the background the store's notice says it; here, the usual message.
    const inBackground = !!tasks.byId(task.id)?.background;
    // Applied: these scripts can't run again, and the finished task keeps
    // only the panel's detail (reopening the dialog would offer Ejecutar).
    stale.value = 'applied';
    task.setReopen(undefined);
    task.finish(undefined, toRun.map((s) => summaryOf(s)).join(' · '));
    runTaskHandle = null;
    runTaskId.value = null;
    sync.open = false;
    if (!alive) return;
    if (!inBackground) ElMessage.success(t('dataCompare:applied'));
    await compare();
  } catch (e) {
    // Only compare() or the store can throw here; the run itself is handled above.
    stale.value ??= 'stopped';
    task.setReopen(undefined);
    if (task.isCancelling) task.cancelled(appliedText());
    else {
      scriptError.value = errorMessage(e);
      task.fail(e);
    }
  } finally {
    if (pending) clearTimeout(pending);
    applying.value = false;
    task.setReopen(undefined);
    if (runTaskHandle === task) runTaskHandle = null;
    if (runTaskId.value === task.id) runTaskId.value = null;
  }
}
// A new compare (the user's or the one after a run): scripts built from the
// old one no longer match the data, so the last build's "Ver detalle" can't
// reopen them with Ejecutar enabled. A run in progress keeps its own.
watch(() => result.value?.id, () => {
  builtTaskHandle?.setReopen(undefined);
  builtTaskHandle = null;
  if (!applying.value && !building.value) scripts.value = [];
});

// -- AI (docs/data-compare.md, "With AI"): it only suggests. It gets counts and
// typical gaps, the columns and the user's words: never a row's values. -------
const ui = useUiStore();
const aiBusy = ref<'' | 'explain' | 'filter' | 'key'>('');
const explanation = ref<string | null>(null);
const explainParts = computed(() => (explanation.value ? markdownParts(explanation.value) : []));
const aiAsk = ref('');
const aiNote = ref('');
let aiRun: string | null = null;
onBeforeUnmount(() => { if (aiRun) aiTaskApi.cancel(aiRun).catch(() => {}); });

/** Runs one AI task; null when there's no AI set up (the panel opens to set one up). */
async function withAi<R>(kind: 'explain' | 'filter' | 'key', run: (a: NonNullable<Awaited<ReturnType<typeof asker>>>) => Promise<R>): Promise<R | null> {
  if (aiBusy.value) return null;
  const a = await asker();
  if (!a) { ElMessage.warning(t('compare:ai.noProvider')); ui.aiOpen = true; return null; }
  aiBusy.value = kind;
  aiRun = a.run_id;
  try {
    return await run(a);
  } catch (e) {
    if (errorKind(e) !== 'cancelled') ElMessage.error(errorMessage(e));
    return null;
  } finally {
    aiBusy.value = '';
    aiRun = null;
  }
}
function stopAi() {
  if (aiRun) aiTaskApi.cancel(aiRun).catch(() => {});
}

async function explain() {
  const r = result.value;
  if (!r) return;
  const got = await withAi('explain', (a) => dataCompareApi.explain(r.id, a));
  if (got) explanation.value = got.text;
}

function applyAiFilter(f: AiFilter) {
  filters.value = Object.fromEntries(f.filters.map((x) => [x.column, x]));
  changedIn.value = view.value === 'changed' ? f.changed_in : [];
  sort.value = f.sort;
  const nothing = !f.filters.length && !f.changed_in.length && !f.sort.length;
  aiNote.value = f.note ?? (nothing ? t('dataCompare:ai.filterNothing') : '');
}
async function askFilter() {
  const r = result.value;
  const text = aiAsk.value.trim();
  if (!r || !text) return;
  const got = await withAi('filter', (a) => dataCompareApi.aiFilter(r.id, view.value, text, a));
  if (got) applyAiFilter(got);
}

/** Key columns for a table without a primary key: a unique index of NOT NULL
 *  columns, else the AI's guess from the columns (with an AI set up). */
async function suggestKey() {
  const l = side(left);
  if (!l || aiBusy.value) return;
  const a = await asker();
  aiBusy.value = 'key';
  aiRun = a?.run_id ?? null;
  try {
    const h = await dataCompareApi.keyHint(l, a);
    if (!h.key.length) {
      ElMessage.info(t(a ? 'dataCompare:ai.keyNone' : 'dataCompare:ai.keyNoneNoAi'));
      return;
    }
    key.value = h.key;
    ElMessage.success({ message: t(h.by === 'unique' ? 'dataCompare:ai.keyUnique' : 'dataCompare:ai.keyAi', { list: h.key.join(', ') }), duration: 5000 });
  } catch (e) {
    if (errorKind(e) !== 'cancelled') ElMessage.error(errorMessage(e));
  } finally {
    aiBusy.value = '';
    aiRun = null;
  }
}
</script>

<template>
  <div class="dc">
    <div class="dc-pick">
      <el-radio-group v-model="mode" size="small" class="dc-mode" :aria-label="$t('dataCompare:query.mode')">
        <el-radio-button value="tables">{{ $t('dataCompare:query.modeTables') }}</el-radio-button>
        <el-radio-button value="queries">{{ $t('dataCompare:query.modeQueries') }}</el-radio-button>
      </el-radio-group>
      <DataCompareQueries
        v-if="readOnly" v-model:left="qLeft" v-model:right="qRight" v-model:pairs="pairs" v-model:form="form"
        :columns="qColumns" :stale="columnsStale" :busy="running" :key-note="keyNote" @read="compare(true)"
      />
      <div v-for="(p, i) in (readOnly ? [] : [left, right])" :key="i" class="dc-side">
        <span class="dc-side-label">{{ i === 0 ? $t('dataCompare:left') : $t('dataCompare:right') }}</span>
        <el-select v-model="p.connectionId" filterable size="small" class="dc-conn">
          <el-option v-for="c in conns.list" :key="c.id" :label="c.name" :value="c.id" />
        </el-select>
        <el-select
          v-if="hasDatabases(p)" v-model="p.database" filterable allow-create default-first-option size="small" class="dc-db"
          :loading="connecting(p)" :disabled="connecting(p)"
          @visible-change="(open: boolean) => open && conns.refreshDatabasesSoon(p.connectionId)"
        >
          <el-option v-for="d in dbsOf(p)" :key="d" :label="d" :value="d" />
        </el-select>
        <el-select
          v-if="schemasOf(p).length > 1" :model-value="schemaPick[sideOf(p)]" filterable clearable size="small" class="dc-schema"
          :placeholder="$t('dataCompare:allSchemas')" :aria-label="$t('dataCompare:schema')"
          @update:model-value="(s: string | undefined) => pickSchema(p, s)"
        >
          <el-option v-for="s in schemasOf(p)" :key="s" :label="s" :value="s" />
        </el-select>
        <el-select
          v-model="p.table" filterable remote :remote-method="(q: string) => searchTables(p, q)" size="small" class="dc-table"
          :placeholder="$t('dataCompare:table')" @visible-change="(open: boolean) => open && searchTables(p, '')"
        >
          <el-option
            v-for="o in tablesIn(p)" :key="tableId(o)" :value="tableId(o)"
            :label="schemaPick[sideOf(p)] || !o.schema ? o.name : `${o.schema}.${o.name}`"
          />
        </el-select>
      </div>
      <div class="dc-actions">
        <template v-if="!readOnly">
          <span class="dc-side-label">{{ $t('dataCompare:keyLabel') }}</span>
          <el-select v-model="key" multiple filterable collapse-tags size="small" class="dc-key" :placeholder="$t('dataCompare:key')">
            <el-option v-for="c in (result?.columns.length ? result.columns : leftColumns)" :key="c" :label="c" :value="c" />
          </el-select>
          <el-button v-if="!key.length && needsKey" size="small" text :loading="aiBusy === 'key'" :title="$t('dataCompare:ai.keyHint')" @click="suggestKey"><el-icon><ei-magic-stick /></el-icon>&nbsp;{{ $t('dataCompare:ai.key') }}</el-button>
        </template>
        <el-checkbox v-model="withEqual" size="small" class="dc-equal" :title="$t('dataCompare:equal.optionHint')">{{ $t('dataCompare:equal.option') }}</el-checkbox>
        <el-button :type="result ? 'default' : 'primary'" size="small" :loading="running" @click="compare()">{{ $t('dataCompare:compare') }}</el-button>
        <el-button v-if="!readOnly" size="small" :loading="turning" :disabled="running || !side(left) || !side(right)" :title="$t('dataCompare:toQueries.hint')" @click="toQueries">{{ $t('dataCompare:toQueries.button') }}</el-button>
        <!-- Same as the schema compare: choose with the arrows, then sync. -->
        <el-button v-if="result && !readOnly" size="small" :type="totalChosen ? 'primary' : 'default'" :disabled="!totalChosen" @click="openSync">
          {{ $t('compare:sync.button') }}<span v-if="totalChosen" class="dc-count">{{ fmtN(totalChosen) }}</span>
        </el-button>
      </div>
    </div>

    <div v-if="mismatch && !readOnly" class="dc-mismatch" role="alert"><el-icon><ei-warning-filled /></el-icon>{{ mismatchText }}</div>
    <div v-if="running && live.run" class="dc-progress" role="status">
      <span class="dc-progress-phase">{{ live.cancelling ? $t('dataCompare:progress.cancelling') : phaseText }}</span>
      <span v-if="live.phase !== 'columns'">{{ $t('dataCompare:progress.rows', { left: fmtN(live.left), right: fmtN(live.right) }) }}</span>
      <span v-if="live.phase === 'loading_differences'">{{ $t('dataCompare:progress.differences', { n: fmtN(live.differences) }) }}</span>
      <span class="dc-progress-time">{{ elapsed }}</span>
      <span style="flex: 1" />
      <el-button size="small" :disabled="live.cancelling" @click="cancelCompare">{{ $t('common:cancel') }}</el-button>
    </div>
    <div v-if="error" class="dc-error" role="alert">{{ error }}</div>
    <div v-else-if="cancelled && !running" class="dc-hint2 dc-cancelled">{{ $t('dataCompare:cancelled') }}</div>

    <template v-if="result">
      <div class="dc-compared">{{ $t('dataCompare:compared', { count: result.counts.left, left: fmtN(result.counts.left), right: fmtN(result.counts.right) }) }}</div>
      <div class="dc-summary">
        <button v-if="equalListed" class="dc-same" :class="{ on: view === 'equal' }" @click="view = 'equal'"><b>{{ fmtN(result.counts.same) }}</b> {{ $t('dataCompare:same') }}</button>
        <span v-else class="dc-same" :title="$t('dataCompare:equal.notListed')"><b>{{ fmtN(result.counts.same) }}</b> {{ $t('dataCompare:same') }}</span>
        <button :class="{ on: view === 'changed' }" @click="view = 'changed'"><b>{{ fmtN(result.counts.changed) }}</b> {{ $t('dataCompare:changed') }}</button>
        <button :class="{ on: view === 'only_left' }" @click="view = 'only_left'"><b>{{ fmtN(result.counts.only_left) }}</b> {{ $t('dataCompare:onlyLeft') }}</button>
        <button :class="{ on: view === 'only_right' }" @click="view = 'only_right'"><b>{{ fmtN(result.counts.only_right) }}</b> {{ $t('dataCompare:onlyRight') }}</button>
        <el-button size="small" class="dc-export" :disabled="!exportRows" :title="$t('dataCompare:export.hint')" @click="openExport">
          <el-icon><ei-download /></el-icon>&nbsp;{{ $t('dataCompare:export.button') }}
        </el-button>
        <span style="flex: 1" />
        <span v-if="readOnly" class="dc-ro" :title="$t('dataCompare:query.readOnly')">{{ $t('dataCompare:query.readOnlyShort') }}</span>
        <template v-else>
          <el-button size="small" :disabled="filtering || (!result.counts.changed && !result.counts.only_left)" :title="$t(filtering ? 'dataCompare:matchFiltered' : 'dataCompare:matchHint')" @click="matchSide('right')">{{ $t('dataCompare:syncRight') }}</el-button>
          <el-button size="small" :disabled="filtering || (!result.counts.changed && !result.counts.only_right)" :title="$t(filtering ? 'dataCompare:matchFiltered' : 'dataCompare:matchHint')" @click="matchSide('left')">{{ $t('dataCompare:syncLeft') }}</el-button>
        </template>
      </div>
      <div v-if="!readOnly && diffView && result.counts[diffView]" class="dc-bulk">
        <span>{{ $t('dataCompare:bulk', { count: chosen(diffView), n: fmtN(chosen(diffView)) }) }}</span>
        <button :class="{ on: allIs(diffView, 'left') }" :title="filtering ? $t('dataCompare:allFiltered') : arrowTip(diffView, 'left')" @click="setAll(diffView, 'left')">{{ $t('dataCompare:allLeft') }}</button>
        <button :class="{ on: allIs(diffView, 'right') }" :title="filtering ? $t('dataCompare:allFiltered') : arrowTip(diffView, 'right')" @click="setAll(diffView, 'right')">{{ $t('dataCompare:allRight') }}</button>
        <button :class="{ on: allIs(diffView, 'none') }" :title="filtering ? $t('dataCompare:allFiltered') : undefined" @click="setAll(diffView, 'none')">{{ $t('dataCompare:allNone') }}</button>
      </div>
      <div v-if="result.diff_truncated || equalCut || result.duplicate_keys || result.only_left_columns.length || result.only_right_columns.length" class="dc-notes">
        <div v-if="result.diff_truncated">{{ $t('dataCompare:truncated', { total: fmtN(totalDiffs), limit: fmtN(result.diff_limit) }) }}</div>
        <div v-if="equalCut">{{ $t('dataCompare:equal.truncated', { total: fmtN(result.counts.same), limit: fmtN(listedOf('equal')) }) }}</div>
        <div v-if="result.duplicate_keys">{{ $t('dataCompare:duplicates', { count: result.duplicate_keys }) }}<template v-if="readOnly"> {{ $t('dataCompare:query.duplicatesHint') }}</template></div>
        <div v-if="result.only_left_columns.length">{{ $t('dataCompare:onlyLeftColumns', { list: result.only_left_columns.join(', ') }) }}</div>
        <div v-if="result.only_right_columns.length">{{ $t('dataCompare:onlyRightColumns', { list: result.only_right_columns.join(', ') }) }}</div>
      </div>
      <div v-if="result.counts.changed || result.counts.only_left || result.counts.only_right" class="dc-ai">
        <el-input
          v-model="aiAsk" size="small" clearable class="dc-ai-ask" :disabled="!!aiBusy"
          :placeholder="$t('dataCompare:ai.askPlaceholder')" :title="$t('dataCompare:ai.askHint', { provider: providerLabel() || $t('compare:ai.theAi') })"
          @keyup.enter="askFilter"
        >
          <template #prefix><el-icon><ei-magic-stick /></el-icon></template>
        </el-input>
        <el-button size="small" :loading="aiBusy === 'filter'" :disabled="!aiAsk.trim() || (!!aiBusy && aiBusy !== 'filter')" @click="askFilter">{{ $t('dataCompare:ai.filter') }}</el-button>
        <el-button size="small" :loading="aiBusy === 'explain'" :disabled="!!aiBusy && aiBusy !== 'explain'" :title="$t('dataCompare:ai.explainHint', { provider: providerLabel() || $t('compare:ai.theAi') })" @click="explain">{{ $t('dataCompare:ai.explain') }}</el-button>
        <el-button v-if="aiBusy" size="small" text @click="stopAi">{{ $t('common:stop') }}</el-button>
        <span v-if="aiNote" class="dc-ai-note">{{ aiNote }}</span>
      </div>
      <div v-if="explanation" class="dc-explain">
        <div class="dc-explain-head">
          <span>{{ $t('dataCompare:ai.explained', { provider: providerLabel() || $t('compare:ai.theAi') }) }}</span>
          <button :aria-label="$t('common:close')" :title="$t('common:close')" @click="explanation = null">×</button>
        </div>
        <template v-for="(p, i) in explainParts" :key="i">
          <!-- eslint-disable-next-line vue/no-v-html -- escaped first by composables/markdown.ts: no raw HTML -->
          <div v-if="p.kind === 'text'" class="dc-explain-md nm-selectable" v-html="p.html" />
          <pre v-else class="dc-explain-code nm-selectable">{{ p.code }}</pre>
        </template>
      </div>
      <div v-if="chips.length" class="dc-chips">
        <span class="dc-chips-label">{{ $t('dataCompare:filtersLabel') }}</span>
        <span v-for="c in chips" :key="c.key" class="dc-chip">{{ c.label }}<button :aria-label="$t('dataCompare:removeFilter')" :title="$t('dataCompare:removeFilter')" @click="c.remove()">×</button></span>
        <button class="dc-chips-clear" @click="clearFilters">{{ $t('dataCompare:clearFilters') }}</button>
      </div>
      <div class="dc-grid-wrap">
        <table class="dc-grid">
          <thead>
            <tr>
              <th v-if="!readOnly && diffView" class="dc-arrows-h" />
              <th v-for="(c, j) in result.columns" :key="c" :class="{ key: j < result.key.length }" :title="rightNameOf(j)">
                <span class="dc-th">
                  <button class="dc-th-name" :title="$t('dataCompare:sortHint')" @click="sortClick($event, c)">
                    {{ c }}<span v-if="sortOf(c)" class="dc-th-sort">{{ sortOf(c)!.descending ? '▼' : '▲' }}<sup v-if="sort.length > 1">{{ sortPlace(c) }}</sup></span>
                  </button>
                  <button
                    class="dc-th-more" :class="{ on: filters[c] || (view === 'changed' && changedIn.includes(c)) }"
                    :aria-label="$t('dataCompare:columnMenu', { column: c })" :title="$t('dataCompare:columnMenu', { column: c })"
                    @mousedown.stop @click="openMenu($event, j)"
                  ><el-icon><ei-more-filled /></el-icon></button>
                </span>
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="r in shown" :key="r.index" :class="diffView ? `go-${dirOf(diffView, r.index)}` : undefined">
              <td v-if="!readOnly && diffView" class="dc-arrows">
                <button :class="{ on: dirOf(diffView, r.index) === 'left' }" :title="arrowTip(diffView, 'left')" @click="toggle(diffView, r.index, 'left')">←</button>
                <button :class="{ on: dirOf(diffView, r.index) === 'right' }" :title="arrowTip(diffView, 'right')" @click="toggle(diffView, r.index, 'right')">→</button>
              </td>
              <td v-for="(c, j) in result.columns" :key="c" :class="{ diff: r.diff.includes(j), key: j < result.key.length }" @dblclick="openCell(j, r.left[j])">
                <template v-if="r.right && r.diff.includes(j)">
                  <div class="dc-l" :title="sideTitle(r, j, 'left')" @dblclick.stop="openCell(j, r.left[j], 'left')">
                    <VectorValue v-if="diffOf(r, j)" :preview="diffOf(r, j)!.left" :meta="vecMetas[j]" :from="diffOf(r, j)!.start || null" />
                    <VectorValue v-else-if="vecOf(r.left, j)" :preview="vecOf(r.left, j)!" :meta="vecMetas[j]" />
                    <template v-else>{{ show(r.left[j]) }}</template>
                  </div>
                  <div class="dc-r" :title="sideTitle(r, j, 'right')" @dblclick.stop="openCell(j, r.right[j], 'right')">
                    <VectorValue v-if="diffOf(r, j)" :preview="diffOf(r, j)!.right" :meta="vecMetas[j]" :from="diffOf(r, j)!.start || null" />
                    <VectorValue v-else-if="vecOf(r.right, j)" :preview="vecOf(r.right, j)!" :meta="vecMetas[j]" />
                    <template v-else>{{ show(r.right[j]) }}</template>
                  </div>
                </template>
                <VectorValue v-else-if="vecOf(r.left, j)" :preview="vecOf(r.left, j)!" :meta="vecMetas[j]" />
                <template v-else>{{ show(r.left[j]) }}</template>
              </td>
            </tr>
          </tbody>
        </table>
        <div v-if="!shown.length" class="dc-empty">{{ $t(filtering ? 'dataCompare:noneMatch' : 'dataCompare:nothing') }}</div>
        <div class="dc-more">{{ shownNote }}</div>
      </div>
      <div v-if="menu" class="dc-menu" :style="{ left: `${menu.x}px`, top: `${menu.y}px` }" @mousedown.stop @keydown.esc="closeMenu">
        <div class="dc-menu-title">{{ menu.column }}</div>
        <div class="dc-menu-sort">
          <button :class="{ on: sortOf(menu.column)?.descending === false }" @click="menuSort(false)">▲ {{ $t('dataCompare:sortAsc') }}</button>
          <button :class="{ on: sortOf(menu.column)?.descending === true }" @click="menuSort(true)">▼ {{ $t('dataCompare:sortDesc') }}</button>
        </div>
        <el-select v-model="menu.op" size="small" :teleported="false" class="dc-menu-op">
          <el-option v-for="o in menuOps" :key="o.op" :label="o.label" :value="o.op" />
        </el-select>
        <el-input v-if="menuNeedsValue" v-model="menu.value" size="small" autofocus :placeholder="$t('dataCompare:filterValue')" @keyup.enter="applyMenu" />
        <el-checkbox v-if="view === 'changed'" v-model="menu.changed" size="small">{{ $t('dataCompare:changedHere') }}</el-checkbox>
        <div class="dc-menu-actions">
          <el-button size="small" @click="clearMenu">{{ $t('common:clear') }}</el-button>
          <el-button size="small" type="primary" @click="applyMenu">{{ $t('common:filter') }}</el-button>
        </div>
      </div>
    </template>
    <div v-else-if="!running && !error" class="dc-hint">{{ $t(readOnly ? 'dataCompare:query.hint' : 'dataCompare:hint') }}</div>

    <CellViewer v-if="viewer" :title="viewer.title" :value="viewer.value" :vector="viewer.vector" @close="viewer = null" />
    <ExportDialog
      v-if="exporting" :columns="[]" :rows="[]" :total-rows="0" :truncated="false" :source="null"
      :title="exportTitle" :dialect="exportDialect" :compare="exporting" @close="exporting = null"
    />
    <el-dialog v-model="sync.open" :title="$t('dataCompare:syncTitle')" width="760px" append-to-body>
      <div v-if="building" v-loading="true" class="dc-building" />
      <el-tabs v-if="scripts.length" v-model="sync.tab">
        <el-tab-pane v-for="sc in scripts" :key="sc.side" :name="sc.side" :label="`${sc.side === 'left' ? $t('dataCompare:left') : $t('dataCompare:right')} · ${sideName(sc.side)}`">
          <p class="dc-hint2">{{ $t('dataCompare:scriptSummary', { parts: summaryOf(sc) }) }}</p>
          <pre class="dc-script nm-selectable">{{ sc.script || $t('dataCompare:noChanges') }}</pre>
        </el-tab-pane>
      </el-tabs>
      <p v-if="scripts.length > 1" class="dc-hint2">{{ $t('dataCompare:bothSides') }}</p>
      <div v-if="mismatch" class="dc-mismatch in-dialog" role="alert"><el-icon><ei-warning-filled /></el-icon>{{ mismatchText }}</div>
      <div v-if="scriptError" class="dc-error" role="alert">{{ scriptError }}</div>
      <div v-if="stale && !applying" class="dc-mismatch in-dialog" role="alert">
        <el-icon><ei-warning-filled /></el-icon>{{ stale === 'applied' ? $t('tasks:dataCompare.applied') : $t('tasks:dataSync.stale') }}
        <el-button link type="primary" :disabled="!result || running || building" @click="openSync">{{ $t('tasks:dataSync.regenerate') }}</el-button>
      </div>
      <template #footer>
        <div class="dc-foot">
          <el-button :disabled="!currentScript?.script" @click="copyScript">{{ $t('common:copy') }}</el-button>
          <el-button :disabled="!currentScript?.script" @click="openInQuery">{{ $t('dataCompare:openInQuery') }}</el-button>
          <span style="flex: 1" />
          <template v-if="building">
            <el-button @click="sync.open = false">{{ $t('common:close') }}</el-button>
            <el-button @click="toBackground">{{ $t('tasks:panel.background') }}</el-button>
          </template>
          <template v-else-if="applying">
            <el-button :disabled="cancelling" @click="cancelRun">{{ cancelling ? $t('tasks:panel.cancelling') : $t('tasks:panel.cancel') }}</el-button>
            <el-button @click="toBackground">{{ $t('tasks:panel.background') }}</el-button>
          </template>
          <el-button v-else @click="sync.open = false">{{ $t('common:cancel') }}</el-button>
          <el-button type="primary" :loading="applying" :disabled="!!stale || building || !scripts.some((x) => x.script.trim())" @click="apply">{{ $t('dataCompare:run') }}</el-button>
        </div>
      </template>
    </el-dialog>
  </div>
</template>

<style scoped>
.dc { display: flex; flex-direction: column; height: 100%; min-height: 0; background: var(--ide-editor); }
/* Scrolls when it doesn't fit (a short window, a long column table): its
   buttons stay reachable, and the result keeps at least the grid's minimum. */
.dc-pick { display: flex; flex-wrap: wrap; gap: 8px 18px; align-items: center; padding: 10px 14px; border-bottom: 1px solid var(--nm-border); flex: 0 1 auto; min-height: 0; overflow-y: auto; }
/* The key and the button always on their own line, at the left. */
.dc-side { display: flex; align-items: center; gap: 6px; }
.dc-side-label { font-size: 11px; font-weight: 600; letter-spacing: .05em; text-transform: uppercase; color: var(--nm-text-dim); }
.dc-conn { width: 180px; }
.dc-db { width: 150px; }
.dc-table { width: 220px; }
.dc-schema { width: 150px; }
.dc-actions { display: flex; gap: 6px; align-items: center; flex-basis: 100%; }
.dc-mode { flex-basis: 100%; }
.dc-ro { font-size: 12px; color: var(--nm-text-dim); }
.dc-key { width: 320px; }
.dc-ai { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; padding: 6px 14px; border-bottom: 1px solid var(--nm-border); }
.dc-ai-ask { width: 420px; max-width: 100%; }
.dc-ai-note { color: var(--nm-text-dim); font-size: 12px; }
.dc-explain { margin: 8px 14px; padding: 8px 12px; border: 1px solid var(--nm-border); border-left: 3px solid var(--nm-accent); border-radius: 4px; max-height: 260px; overflow: auto; font-size: 13px; }
.dc-explain-head { display: flex; align-items: center; justify-content: space-between; color: var(--nm-text-dim); font-size: 12px; margin-bottom: 4px; }
.dc-explain-head button { border: none; background: none; cursor: pointer; color: var(--nm-text-dim); font-size: 16px; line-height: 1; }
.dc-explain-md :deep(p) { margin: 4px 0; }
.dc-explain-code { white-space: pre-wrap; font-size: 12px; }
.dc-count { margin-left: 6px; padding: 0 6px; border-radius: 8px; font-size: 11px; line-height: 16px; background: var(--nm-overlay-count); }
.dc-bulk { display: flex; align-items: center; gap: 6px; padding: 6px 14px; border-bottom: 1px solid var(--nm-border); font-size: 12px; color: var(--nm-text-dim); }
.dc-bulk button { border: 1px solid var(--nm-border); border-radius: 3px; background: none; color: var(--nm-text); padding: 2px 8px; font: inherit; cursor: pointer; }
.dc-bulk button.on { background: var(--ide-selection); border-color: var(--ide-focus, var(--el-color-primary)); }
.dc-grid th.dc-arrows-h { width: 52px; }
.dc-arrows { white-space: nowrap; padding: 0 4px !important; }
.dc-arrows button { width: 20px; height: 18px; padding: 0; border: 1px solid transparent; border-radius: 3px; background: none; color: var(--nm-text-dim); font: inherit; cursor: pointer; }
.dc-arrows button:hover { border-color: var(--nm-border); color: var(--nm-text-strong); }
.dc-arrows button:disabled { opacity: 0.35; cursor: not-allowed; border-color: transparent; }
.dc-arrows button.on { background: var(--el-color-primary); color: #fff; }
.dc-grid tr.go-left td:not(.dc-arrows), .dc-grid tr.go-right td:not(.dc-arrows) { background: color-mix(in srgb, var(--el-color-primary) 8%, transparent); }
.dc-building { height: 80px; }
.dc-mismatch { display: flex; align-items: center; gap: 8px; margin: 10px 14px 0; padding: 8px 10px; border-radius: 3px; border: 1px solid color-mix(in srgb, var(--nm-warning) 55%, transparent); background: color-mix(in srgb, var(--nm-warning) 12%, transparent); color: var(--nm-text-strong); font-size: 12.5px; }
.dc-mismatch .el-icon { color: var(--nm-warning); flex: none; }
.dc-mismatch.in-dialog { margin: 8px 0 0; }
.dc-error { margin: 10px 14px; padding: 8px 10px; border-radius: 3px; border: 1px solid color-mix(in srgb, var(--nm-danger) 50%, transparent); background: color-mix(in srgb, var(--nm-danger) 10%, transparent); color: var(--nm-text); white-space: pre-wrap; }
.dc-summary { display: flex; align-items: center; gap: 6px; padding: 8px 14px; border-bottom: 1px solid var(--nm-border); font-size: 12.5px; }
.dc-summary button { border: 1px solid var(--nm-border); border-radius: 12px; background: none; color: var(--nm-text); padding: 3px 10px; font: inherit; cursor: pointer; }
.dc-summary button.on { background: var(--ide-selection); border-color: var(--ide-focus, var(--el-color-primary)); color: var(--nm-text-strong); }
.dc-same { color: var(--nm-text-dim); margin-right: 6px; }
.dc-equal { margin: 0 4px 0 6px; }
.dc-export { margin-left: 6px; }
.dc-notes { padding: 6px 14px; font-size: 12px; color: var(--nm-warning); border-bottom: 1px solid var(--nm-border); }
.dc-progress { display: flex; align-items: center; flex-wrap: wrap; gap: 6px 14px; padding: 8px 14px; border-bottom: 1px solid var(--nm-border); font-size: 12.5px; color: var(--nm-text); }
.dc-progress-phase { font-weight: 600; color: var(--nm-text-strong); }
.dc-progress-time { color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.dc-compared { padding: 8px 14px 0; font-size: 12.5px; color: var(--nm-text-dim); }
.dc-cancelled { padding: 10px 14px 0; }
.dc-grid-wrap { flex: 1; min-height: 160px; overflow: auto; }
.dc-grid { border-collapse: collapse; font-size: 12px; font-family: var(--nm-mono); }
.dc-grid th { position: sticky; top: 0; background: var(--nm-bg-elev); color: var(--nm-text-dim); font-weight: 500; text-align: left; padding: 4px 10px; white-space: nowrap; border-bottom: 1px solid var(--nm-border); }
.dc-grid th.key { color: var(--nm-text-strong); }
.dc-th { display: inline-flex; align-items: center; gap: 4px; }
.dc-th-name { border: none; background: none; padding: 0; color: inherit; font: inherit; cursor: pointer; }
.dc-th-name:hover { color: var(--nm-text-strong); }
.dc-th-sort { margin-left: 4px; color: var(--el-color-primary); font-size: 10px; }
.dc-th-sort sup { font-size: 8px; }
.dc-th-more { display: inline-flex; border: none; border-radius: 3px; background: none; padding: 1px 2px; color: var(--nm-text-muted); cursor: pointer; }
.dc-th-more:hover { background: var(--ide-selection); color: var(--nm-text-strong); }
.dc-th-more.on { background: var(--el-color-primary); color: #fff; }
.dc-chips { display: flex; flex-wrap: wrap; align-items: center; gap: 6px; padding: 6px 14px; border-bottom: 1px solid var(--nm-border); font-size: 12px; }
.dc-chips-label { color: var(--nm-text-dim); }
.dc-chip { display: inline-flex; align-items: center; gap: 4px; padding: 1px 4px 1px 8px; border: 1px solid var(--nm-border); border-radius: 10px; color: var(--nm-text); }
.dc-chip button { border: none; background: none; padding: 0 3px; color: var(--nm-text-dim); cursor: pointer; font-size: 13px; line-height: 1; }
.dc-chip button:hover { color: var(--nm-text-strong); }
.dc-chips-clear { border: none; background: none; padding: 0 4px; color: var(--el-color-primary); cursor: pointer; font-size: 12px; }
.dc-menu { position: fixed; z-index: 2000; width: 280px; display: flex; flex-direction: column; gap: 8px; padding: 10px; border: 1px solid var(--nm-border); border-radius: 6px; background: var(--nm-bg-elev); box-shadow: 0 6px 20px rgba(0, 0, 0, 0.35); font-size: 12px; }
.dc-menu-title { font-weight: 600; color: var(--nm-text-strong); font-family: var(--nm-mono); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.dc-menu-sort { display: flex; gap: 6px; }
.dc-menu-sort button { flex: 1; border: 1px solid var(--nm-border); border-radius: 3px; background: none; padding: 3px 6px; color: var(--nm-text); cursor: pointer; font-size: 11.5px; }
.dc-menu-sort button:hover { border-color: var(--nm-text-dim); }
.dc-menu-sort button.on { background: var(--ide-selection); border-color: var(--ide-focus, var(--el-color-primary)); }
.dc-menu-actions { display: flex; justify-content: flex-end; gap: 6px; }
.dc-grid td { padding: 3px 10px; border-bottom: 1px solid var(--nm-border-soft); white-space: nowrap; max-width: 320px; overflow: hidden; text-overflow: ellipsis; color: var(--nm-text); }
.dc-grid td.key { color: var(--nm-text-strong); }
.dc-grid td.diff { background: color-mix(in srgb, var(--nm-warning) 10%, transparent); }
.dc-l { color: var(--nm-danger); }
.dc-r { color: var(--nm-success); }
.dc-empty, .dc-hint { padding: 30px 14px; color: var(--nm-text-dim); font-size: 12.5px; }
.dc-more { padding: 6px 14px; color: var(--nm-text-dim); font-size: 11.5px; }
.dc-opts { display: flex; gap: 16px; margin-bottom: 8px; }
.dc-hint2 { margin: 0 0 6px; color: var(--nm-text-dim); font-size: 12.5px; }
.dc-script { margin: 0; padding: 10px 12px; max-height: 45vh; overflow: auto; border: 1px solid var(--nm-border); border-radius: 4px; background: var(--ide-editor, var(--nm-bg-elev)); font-family: var(--nm-mono); font-size: 12px; color: var(--nm-text-strong); white-space: pre-wrap; }
.dc-foot { display: flex; align-items: center; gap: 8px; }
.dc-foot .el-button { margin: 0; }
</style>
