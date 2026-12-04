<script setup lang="ts">
import ConnectionState from '../components/ConnectionState.vue';
import { useConnectionGate } from '../composables/connectionGate';
import { computed, h, onErrorCaptured, onMounted, onUnmounted, reactive, ref, shallowRef, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'i18next-vue';
import { ElMessage, ElMessageBox } from 'element-plus';
import { confirmBox } from '../composables/confirm';
import { errorKind, errorMessage } from '../api/client';
import { compareApi, type CodeObject, type SyncConfirmItem, type SyncRunResult, type SyncScript } from '../api/compare';
import { tb } from '../i18n/backend';
import type { TableSchema } from '../api/schema-types';
import { savedDiagramsApi, type DiagramLayout, type DiagramView, type SavedDiagram } from '../api/savedDiagrams';
import type { DiagramRef } from '../api/savedDiagrams';
import DatabaseDiagram from '../components/DatabaseDiagram.vue';
import DiagramRelationDialog from '../components/DiagramRelationDialog.vue';
import SyncReviewDialog from '../components/SyncReviewDialog.vue';
import RunConfirmDialog from '../components/RunConfirmDialog.vue';
import TableDesignerView from './TableDesignerView.vue';
import { saveBinaryFile, saveTextFile } from '../composables/files';
import {
  changedElsewhere, emptyLayout, keyOf, mergePositions, noteList, noteMap, positionList, positionMap, readLayout, uniqueName, visibleTables, type Pos,
} from '../composables/diagramLayout';
import {
  addRelation, addTable, afterRun, applyEdit, canEditDiagram, currentTables, dependents, diagramSnapshot, draftChanges, dropColumn, dropRelation, dropTable,
  checksOn, editMarks, entryOf, lostData, nameLimit, nameTaken, notRun, proposeFkName, relationIssues, relationText, startDraft, type ColumnRef, type Dependent, type Draft,
} from '../composables/diagramDraft';
import { trackFeature } from '../composables/telemetry';
import { saveModelSnapshot } from '../composables/schemaSnapshot';
import { confirmRows, joinStatements, keepsQuiet, quietKey, syncConfirmItems, type ConfirmRow } from '../composables/runConfirm';
import { runConfirmed } from '../composables/syncRun';
import { isProdConnection } from '../composables/tags';
import { renameSpec } from '../composables/rename';
import { newQuery } from '../composables/actions';
import { diagramSaves } from '../composables/savedDiagrams';
import { dbKey, useConnectionsStore } from '../stores/connections';
import { closeGuards, prodQuietTabs, useTabsStore, type DiagramTab } from '../stores/tabs';

// The ER diagram tab: loads the database structure (tables, keys, foreign
// keys, indexes) through the driver and draws it. A saved diagram
// (docs/er-diagram.md) keeps the tables it shows, where, the zoom and a note
// per table, saved a second after each change; the database's own diagram
// keeps them while the tab is open and "Guardar diagrama…" saves them.
// "Editar" changes the database from the diagram: the edits gather in a draft
// (composables/diagramDraft.ts) that is never saved with the diagram, and
// nothing reaches the database until its script is reviewed and run.

const props = defineProps<{ tab: DiagramTab }>();
const conns = useConnectionsStore();
// Connects first: <ConnectionState> shows "Conectando…", or the error with
// "Ver qué pasa…" and "Reintentar", instead of an empty view.
const { blocked: connBlocked, ensure: ensureConnection } = useConnectionGate(() => props.tab.connectionId);
const tabs = useTabsStore();
const { t } = useTranslation();

/** Every table of the database (not deeply reactive: the draft copies what it changes). */
const schema = shallowRef<TableSchema[] | null>(null);
const error = ref<string | null>(null);
const loading = ref(false);
/** The saved diagram this tab shows; null: the database's own diagram. */
const saved = ref<SavedDiagram | null>(null);
/** The saved diagram is gone (deleted elsewhere). */
const gone = ref(false);
const layout = reactive<DiagramLayout>(emptyLayout());
/** The layout as last saved, to skip saving what didn't change. */
let lastSaved = '';
/** Where the canvas starts when it mounts (it reads them only then). */
const startPositions = shallowRef<Record<string, Pos>>({});
const startView = shallowRef<DiagramView | null>(null);

// Seconds spent reading the structure (a big database takes a while).
const elapsed = ref(0);
let timer: ReturnType<typeof setInterval> | undefined;
onUnmounted(() => clearInterval(timer));

/** The saved diagram, from the explorer's list or the store. */
async function readSaved(id: string): Promise<SavedDiagram | null> {
  const known = conns.diagramById(id);
  if (known) return known;
  try {
    return await savedDiagramsApi.get(id);
  } catch (e) {
    if (errorKind(e) === 'not_found') return null;
    throw e;
  }
}

async function load() {
  loading.value = true;
  error.value = null;
  elapsed.value = 0;
  clearInterval(timer);
  timer = setInterval(() => elapsed.value++, 1000);
  try {
    if (props.tab.diagramId && !saved.value) {
      const d = await readSaved(props.tab.diagramId);
      if (!d) { gone.value = true; return; }
      saved.value = d;
      Object.assign(layout, readLayout(d.layout));
      lastSaved = JSON.stringify(layout);
    }
    if (!(await ensureConnection())) return;
    const tables = await invoke<TableSchema[]>('database_schema', { args: { connection_id: props.tab.connectionId, database: props.tab.database } });
    startPositions.value = positionMap(layout);
    startView.value = layout.view;
    schema.value = tables;
    resetDraft();
  } catch (e) {
    error.value = errorMessage(e);
  } finally {
    loading.value = false;
    clearInterval(timer);
  }
}
onMounted(load);

// A failure drawing the diagram shows up here instead of a blank tab.
const drawError = ref<string | null>(null);
onErrorCaptured((e) => {
  drawError.value = e instanceof Error ? e.message : String(e);
  return false;
});
function retry() {
  drawError.value = null;
  load();
}

// -- the edit draft ---------------------------------------------------------------------------
/** Every table as it will be once the pending changes run (none: as loaded). */
const draft = shallowRef<Draft>(startDraft([]));
const current = computed(() => currentTables(draft.value));
const changes = computed(() => draftChanges(draft.value));

/** The tables the canvas shows: all, or the diagram's subset. */
const shown = computed(() => visibleTables(current.value, layout.tables));

function openTable(x: { schema: string | null; name: string }) {
  const kind = current.value.find((s) => s.schema === x.schema && s.name === x.name)?.kind ?? 'table';
  tabs.openObject(props.tab.connectionId, props.tab.database, { kind, schema: x.schema, name: x.name }, 'data', false);
}

const base = () => t('diagram:tab.fileName', { name: props.tab.database || t('diagram:tab.fileNameDefault') });
function exportSvg(svg: string) {
  saveTextFile(svg, `${base()}.svg`, [{ name: 'SVG', extensions: ['svg'] }]);
}
function exportPng(url: string) {
  saveBinaryFile(url.split(',', 2)[1], `${base()}.png`, [{ name: 'PNG', extensions: ['png'] }]);
}

// -- the layout and its autosave --------------------------------------------------------------
const SAVE_DELAY = 1000;
let saveTimer: ReturnType<typeof setTimeout> | undefined;

/** A plain copy of the layout, as saved. */
const layoutDoc = (): DiagramLayout => JSON.parse(JSON.stringify(layout));

function changed() {
  if (!saved.value) return;
  clearTimeout(saveTimer);
  saveTimer = setTimeout(flush, SAVE_DELAY);
}

/** Saves in flight from this tab, and the dates they wrote (its own saves aren't "changed elsewhere"). */
let inFlight: Promise<unknown> = Promise.resolve();
let saving = 0;
const ownDates = new Set<string>();
/** The explorer's lists had it at some point: once they don't, it was deleted or purged. */
let wasListed = false;

/** Save now what's pending (a saved diagram only): its layout alone, over the version this tab
 *  has. Saved elsewhere since: nothing is written and the stored one is read again. Gone: never
 *  created again; the tab says so. */
function flush(): Promise<unknown> {
  clearTimeout(saveTimer);
  saveTimer = undefined;
  const run = async () => {
    const d = saved.value;
    if (!d || gone.value) return;
    const doc = layoutDoc();
    const text = JSON.stringify(doc);
    if (text === lastSaved) return;
    if (conns.diagramById(d.id)) wasListed = true;
    else if (wasListed) { gone.value = true; return; }
    lastSaved = text;
    saving++;
    try {
      const r = await savedDiagramsApi.saveLayout(d.id, doc, d.updated_at);
      ownDates.add(r.diagram.updated_at);
      if (r.written) saved.value = r.diagram;
      else adopt(r.diagram);
      conns.putDiagram(r.diagram);
    } catch (e) {
      if (errorKind(e) === 'not_found') gone.value = true;
      else { lastSaved = ''; ElMessage.error(errorMessage(e)); }
    } finally {
      saving--;
    }
  };
  // One at a time: each save carries the date the previous one wrote.
  const p = inFlight.then(run, run);
  inFlight = p;
  const id = saved.value?.id;
  if (id) {
    diagramSaves.set(id, p);
    void p.finally(() => { if (diagramSaves.get(id) === p) diagramSaves.delete(id); });
  }
  return p;
}
onUnmounted(() => { if (saveTimer) void flush(); });

/** The canvas starts again from the layout (another window or device changed it). */
const canvasKey = ref(0);
/** Takes the stored diagram as it is now: its layout replaces this tab's. */
function adopt(d: SavedDiagram) {
  clearTimeout(saveTimer);
  saveTimer = undefined;
  saved.value = d;
  Object.assign(layout, readLayout(d.layout));
  lastSaved = JSON.stringify(layout);
  startPositions.value = positionMap(layout);
  startView.value = layout.view;
  canvasKey.value++;
}
// Saved elsewhere (the list reloads on every change): read it again, unless it's this tab's own.
watch(() => (saved.value ? conns.diagramById(saved.value.id) : undefined), (d) => {
  const mine = saved.value;
  if (!d || !mine || saving || ownDates.has(d.updated_at) || d.updated_at === mine.updated_at) return;
  if (changedElsewhere(mine.updated_at, d, layout)) adopt(d);
  else saved.value = d;
});

function onLayout(p: Record<string, Pos>) {
  // Cards the canvas doesn't show keep their stored places; tables gone from the database
  // (and from the pending edits) are forgotten.
  const known = new Set([...(schema.value ?? []), ...current.value].map((x) => keyOf(x.schema, x.name)));
  layout.positions = positionList(mergePositions(positionMap(layout), p, known));
  changed();
}
function onView(v: DiagramView) {
  const same = layout.view && layout.view.k === v.k && layout.view.x === v.x && layout.view.y === v.y;
  if (same) return;
  layout.view = { k: v.k, x: v.x, y: v.y };
  changed();
}
// Notes follow the layout's notes only: a save of the diagram hands back a new record, never new notes.
const isSaved = computed(() => !!saved.value);
const notes = computed(() => (isSaved.value ? noteMap(layout) : null));
function onNote(key: string, text: string) {
  layout.notes = noteList({ ...noteMap(layout), [key]: text });
  changed();
}

// -- "Tablas": the subset it shows ------------------------------------------------------------
const tablesFilter = ref('');
const label = (x: { schema: string | null; name: string }) => (x.schema ? `${x.schema}.${x.name}` : x.name);
const tableKeys = computed(() => new Set(shown.value.map((x) => keyOf(x.schema, x.name))));
const listed = computed(() => {
  const q = tablesFilter.value.trim().toLowerCase();
  return current.value.filter((x) => !q || label(x).toLowerCase().includes(q));
});
function toggleTable(x: TableSchema, on: boolean) {
  const all = current.value;
  const now = new Set(tableKeys.value);
  if (on) now.add(keyOf(x.schema, x.name));
  else now.delete(keyOf(x.schema, x.name));
  layout.tables = all.filter((s) => now.has(keyOf(s.schema, s.name))).map((s) => ({ schema: s.schema, name: s.name }));
  // Tables drawn here and not created yet leave the subset if they're discarded.
  const known = new Set((schema.value ?? []).map((s) => keyOf(s.schema, s.name)));
  for (const r of layout.tables) if (!known.has(keyOf(r.schema, r.name))) addedHere.add(keyOf(r.schema, r.name));
  changed();
}
function allTables() {
  layout.tables = null;
  changed();
}

// -- "Editar" ----------------------------------------------------------------------------------
const driver = computed(() => conns.driverOf(props.tab.connectionId));
const editGate = computed(() => canEditDiagram(driver.value, conns.byId(props.tab.connectionId)));
const editing = ref(false);
const diagramRef = ref<InstanceType<typeof DatabaseDiagram> | null>(null);
/** The canvas' edit affordances: the designer's kind, and relations where it draws them. */
const editProps = computed(() => {
  const d = driver.value?.designer;
  return editing.value && editGate.value === 'ok' && d ? { kind: d.kind, relations: d.foreign_keys } : null;
});
const marks = computed(() => (editing.value ? editMarks(draft.value) : undefined));

/** Ask before pending changes are thrown away; true: go on. */
async function discardAsked(): Promise<boolean> {
  const count = changes.value.length;
  if (!count) return true;
  return confirmBox(t('diagram:edit.discardConfirm', { count }), t('diagram:edit.discard'), {
    type: 'warning', confirmButtonText: t('diagram:edit.discard'), cancelButtonText: t('common:cancel'),
  }).then(() => true, () => false);
}
/** Back to the database as loaded: tables drawn here leave the diagram's subset too. */
function resetDraft() {
  draft.value = startDraft(schema.value ?? []);
  codeObjects = null;
  if (layout.tables) {
    const known = new Set((schema.value ?? []).map((x) => keyOf(x.schema, x.name)));
    const kept = layout.tables.filter((r) => known.has(keyOf(r.schema, r.name)) || !addedHere.has(keyOf(r.schema, r.name)));
    if (kept.length !== layout.tables.length) { layout.tables = kept; changed(); }
  }
  addedHere.clear();
}
/** Tables drawn here and put in the diagram's subset (they leave it if discarded). */
const addedHere = new Set<string>();

async function toggleEdit() {
  if (!editing.value) { editing.value = true; return; }
  if (!(await discardAsked())) return;
  resetDraft();
  editing.value = false;
}
async function discard() {
  if (!(await discardAsked())) return;
  resetDraft();
}
// Closing the tab with pending changes asks first.
watch(() => changes.value.length > 0, (pending) => {
  if (pending) closeGuards.set(props.tab.id, discardAsked);
  else closeGuards.delete(props.tab.id);
});
onUnmounted(() => closeGuards.delete(props.tab.id));

// The side panel: the table designer on the draft's copy of a table.
const panel = reactive<{ open: boolean; id: string | null; alter: boolean; initial?: TableSchema; base?: TableSchema }>({ open: false, id: null, alter: false });
const schemaNames = computed(() => [...new Set(current.value.map((x) => x.schema ?? '').filter(Boolean))].sort());
const existing = computed(() => current.value.map((x) => ({ schema: x.schema, name: x.name, columns: x.columns.map((c) => c.name) })));

function newTable(at?: Pos) {
  diagramRef.value?.placeNext(at ?? diagramRef.value.center());
  Object.assign(panel, { open: true, id: null, alter: false, initial: undefined, base: undefined });
}
function editTable(ref: DiagramRef) {
  const e = entryOf(draft.value, ref);
  if (!e?.table) return;
  Object.assign(panel, { open: true, id: e.id, alter: !!e.base, initial: e.table, base: e.base ?? undefined });
}
function onApply(table: TableSchema, baseline: TableSchema | null) {
  const ref = { schema: table.schema, name: table.name };
  if (nameTaken(draft.value, ref, panel.id)) {
    ElMessage.error(t('diagram:edit.nameTaken', { name: label(table) }));
    return;
  }
  const k = keyOf(table.schema, table.name);
  if (panel.id === null) {
    draft.value = addTable(draft.value, table);
    if (layout.tables) {
      layout.tables = [...layout.tables, ref];
      addedHere.add(k);
      changed();
    }
  } else {
    const before = draft.value.entries.find((e) => e.id === panel.id)?.table;
    const r = applyEdit(draft.value, panel.id, table, baseline);
    draft.value = r.draft;
    if (r.dropped.length) ElMessage.warning(t('diagram:edit.relationsDropped', { count: r.dropped.length }));
    // A table drawn here, renamed: its card stays, and so does its place in the subset.
    if (before && keyOf(before.schema, before.name) !== k) {
      const old = { schema: before.schema, name: before.name };
      diagramRef.value?.rekey(old, ref);
      if (layout.tables) {
        layout.tables = layout.tables.map((x) => (x.schema === old.schema && x.name === old.name ? ref : x));
        addedHere.delete(keyOf(old.schema, old.name));
        addedHere.add(k);
        changed();
      }
    }
  }
  panel.open = false;
}

// Relations drawn on the canvas.
const relation = reactive<{ open: boolean; from: ColumnRef | null; to: ColumnRef | null; name: string; warnings: string[] }>({
  open: false, from: null, to: null, name: '', warnings: [],
});
const colText = (c: ColumnRef) => `${label(c)}(${c.column})`;
function onDrawRelation(from: ColumnRef, to: ColumnRef) {
  const issues = relationIssues(draft.value, from, to);
  if (issues.includes('sameColumn')) { ElMessage.warning(t('diagram:relation.sameColumn')); return; }
  if (issues.includes('exists')) { ElMessage.warning(t('diagram:relation.exists')); return; }
  const typeOf = (c: ColumnRef) => entryOf(draft.value, c)?.table?.columns.find((x) => x.name === c.column)?.data_type ?? '';
  const warnings: string[] = [];
  if (issues.includes('typeMismatch')) warnings.push(t('diagram:relation.typeMismatch', { from: typeOf(from), to: typeOf(to) }));
  if (issues.includes('targetNotUnique')) warnings.push(t('diagram:relation.targetNotUnique', { column: colText(to) }));
  const fold = renameSpec(props.tab.connectionId)?.fold ?? 'none';
  Object.assign(relation, {
    open: true, from, to, warnings,
    name: proposeFkName(draft.value, from, to, driver.value?.dialect ?? '', fold, nameMax.value),
  });
}
/** How long the engine's names may be (Oracle's depends on the server's version). */
const nameMax = computed(() => nameLimit(driver.value?.dialect ?? '', conns.live[props.tab.connectionId]?.serverVersion ?? ''));
function onRelation(r: { name: string; on_delete: string | null; on_update: string | null }) {
  if (!relation.from || !relation.to) return;
  draft.value = addRelation(draft.value, { from: relation.from, to: relation.to, ...r });
}

// Deletes: each one asks, naming the relations that go with it.
function confirmDelete(text: string, deps: Dependent[], checks: { name: string | null; expression: string }[] = []): Promise<boolean> {
  const message = h('div', { class: 'dt-confirm' }, [
    h('p', text),
    ...(deps.length ? [
      h('p', t('diagram:edit.dependents')),
      h('ul', deps.map((d) => h('li', h('code', relationText(d.table, d.fk))))),
    ] : []),
    ...(checks.length ? [
      h('p', t('diagram:edit.checksDependents')),
      h('ul', checks.map((c) => h('li', h('code', c.name ? `${c.name}: ${c.expression}` : c.expression)))),
    ] : []),
  ]);
  return confirmBox(message, t('common:delete'), {
    type: 'warning', confirmButtonText: t('common:delete'), cancelButtonText: t('common:cancel'),
  }).then(() => true, () => false);
}
async function onDeleteTable(ref: DiagramRef) {
  const e = entryOf(draft.value, ref);
  if (!e) return;
  if (!(await confirmDelete(t('diagram:edit.deleteTableConfirm', { name: label(ref) }), dependents(draft.value, ref)))) return;
  draft.value = dropTable(draft.value, e.id);
  const k = keyOf(ref.schema, ref.name);
  if (!e.base && layout.tables && addedHere.has(k)) {
    layout.tables = layout.tables.filter((x) => keyOf(x.schema, x.name) !== k);
    addedHere.delete(k);
    changed();
  }
}
async function onDeleteColumn(ref: DiagramRef, column: string) {
  const e = entryOf(draft.value, ref);
  if (!e) return;
  const text = t('diagram:edit.deleteColumnConfirm', { column, table: label(ref) });
  if (!(await confirmDelete(text, dependents(draft.value, ref, column), checksOn(draft.value, ref, column)))) return;
  draft.value = dropColumn(draft.value, e.id, column);
}
async function onDeleteRelation(ref: DiagramRef, index: number) {
  const e = entryOf(draft.value, ref);
  const fk = e?.table?.foreign_keys[index];
  if (!e || !fk) return;
  if (!(await confirmDelete(t('diagram:edit.deleteRelationConfirm', { relation: relationText(ref, fk) }), []))) return;
  draft.value = dropRelation(draft.value, e.id, index);
}

function openScript(text: string) {
  newQuery(props.tab.connectionId, props.tab.database, text).catch((e) => ElMessage.error(errorMessage(e)));
}

// -- "Ver script" and run -------------------------------------------------------------------------
/** The database's code objects, read once per draft (views over changed tables are made again). */
let codeObjects: CodeObject[] | null = null;
const review = reactive<{
  open: boolean; loading: boolean; script: SyncScript; running: boolean; error: string | null; lost: string[]; stale: boolean;
  /** After a partial run: the statements that didn't apply (the diagram was read again). */
  notRun: string[];
}>({
  open: false, loading: false, script: { statements: [], warnings: [] }, running: false, error: null, lost: [], stale: false, notRun: [],
});
const where = computed(() => `«${props.tab.database || conns.byId(props.tab.connectionId)?.name || ''}» (${conns.byId(props.tab.connectionId)?.name ?? ''})`);

async function viewScript() {
  const ch = changes.value;
  if (!ch.length || review.loading) return;
  review.loading = true;
  try {
    // Only an ALTER or a DROP can touch a view; new tables need none.
    if (ch.some((c) => c.op !== 'create')) codeObjects ??= (await compareApi.load(props.tab.connectionId, props.tab.database)).objects;
    const script = await compareApi.script(props.tab.connectionId, ch, [], codeObjects ?? []);
    Object.assign(review, { open: true, script, error: null, lost: lostData(ch), stale: false, notRun: [] });
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    review.loading = false;
  }
}

/** Runs the statements as a schema sync, all or nothing where the engine runs DDL in a
 *  transaction. On a production database it lists the statements and asks first (unless this tab
 *  was told not to ask again); null: declined, nothing ran. */
async function runSync(statements: string[]): Promise<SyncRunResult | null> {
  const cid = props.tab.connectionId;
  const db = props.tab.database;
  const key = quietKey(props.tab.id, cid, db);
  const production = isProdConnection(conns.byId(cid), db);
  const atomic = !!renameSpec(cid)?.transactional;
  return runConfirmed(
    (confirmProduction) => compareApi.run(cid, db, statements, crypto.randomUUID(), { atomic, production, confirmProduction }),
    (items) => askProduction(statements, items, key),
    prodQuietTabs.has(key),
  );
}

// -- production: the run confirmation (docs/script-execution.md) --------------------------------
const prodAsk = ref<{ where: string; rows: ConfirmRow[]; key: string; resolve: (ok: boolean) => void } | null>(null);
const prodOpen = ref(false);
function askProduction(statements: string[], items: SyncConfirmItem[], key: string): Promise<boolean> {
  const sep = driver.value?.script_separator ?? '';
  const rows = confirmRows(joinStatements(statements, sep), syncConfirmItems(statements, sep, items), null);
  const where = `${conns.byId(props.tab.connectionId)?.name ?? ''} / ${props.tab.database}`;
  return new Promise<boolean>((resolve) => {
    prodAsk.value = { where, rows, key, resolve };
    prodOpen.value = true;
  });
}
function answerProduction(ok: boolean, quiet: boolean) {
  const ask = prodAsk.value;
  if (ask && keepsQuiet('production', ok, quiet)) prodQuietTabs.add(ask.key);
  ask?.resolve(ok);
  prodAsk.value = null;
}
onUnmounted(() => prodAsk.value?.resolve(false));

/** Before running: what it drops with its data, and the script's warnings. */
function confirmRun(lost: string[], warnings: string[]): Promise<boolean> {
  if (!lost.length && !warnings.length) return Promise.resolve(true);
  const message = h('div', { class: 'dt-confirm' }, [
    ...(lost.length ? [h('p', t('diagram:review.lostConfirm')), h('ul', lost.map((x) => h('li', h('code', x))))] : []),
    ...(warnings.length ? [h('ul', warnings.map((w) => h('li', `${tb(w)}`)))] : []),
  ]);
  return confirmBox(message, t('designer:alter.warningsTitle'), {
    type: 'warning', confirmButtonText: t('designer:alter.runAnyway'), cancelButtonText: t('common:cancel'),
  }).then(() => true, () => false);
}

async function runReview() {
  const sc = review.script;
  if (!sc.statements.length || review.running || review.stale) return;
  if (!(await confirmRun(review.lost, sc.warnings))) return;
  review.running = true;
  review.error = null;
  try {
    const r = await runSync(sc.statements);
    if (!r) return;
    if (r.failed) {
      review.error = `${tb(r.failed[1])} ${r.rolled_back ? t('designer:alter.rolledBack') : t('designer:alter.partial', { done: r.done })}`;
      // Part of it ran and the diagram is read again: what didn't run is listed, to redo.
      if (!r.rolled_back && r.done > 0) review.notRun = notRun(sc.statements, r);
    }
    // Something changed in the database: the draft's starting point is stale.
    if (afterRun(r) === 'reload') {
      review.stale = !!r.failed;
      await reloadAfterRun(!r.failed);
    }
    if (!r.failed) {
      ElMessage.success(t('diagram:review.applied', { count: r.done }));
      trackFeature('schema_sync');
      review.open = false;
    }
  } catch (e) {
    review.error = errorMessage(e);
  } finally {
    review.running = false;
  }
}

/** The database as it is now: the cards keep their places (by table), edit mode ends on success. */
async function reloadAfterRun(leave: boolean) {
  void conns.refreshDatabase(props.tab.connectionId, props.tab.database);
  try {
    schema.value = await invoke<TableSchema[]>('database_schema', { args: { connection_id: props.tab.connectionId, database: props.tab.database } });
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
  resetDraft();
  if (leave) editing.value = false;
}

// -- "Guardar como snapshot…": the diagram's tables, pending changes included ---------------------
function saveSnapshot() {
  const d = driver.value;
  if (!d) return;
  const conn = conns.byId(props.tab.connectionId);
  const db = props.tab.database;
  const { model, scope } = diagramSnapshot(current.value, layout.tables, d.id);
  void saveModelSnapshot(model, {
    kind: 'live', label: `${conn?.name ?? ''} / ${db}`, driver: d.id, database: db, managed: !!conn?.managed,
  }, scope);
}

// -- "Guardar diagrama…": the database's own diagram becomes a saved one --------------------------
async function saveAs() {
  const cid = props.tab.connectionId;
  const db = props.tab.database;
  await conns.loadDiagrams(cid, db);
  const names = (conns.diagrams[dbKey(cid, db)]?.items ?? []).map((d) => d.name);
  let value: string;
  try {
    ({ value } = await ElMessageBox.prompt(t('diagram:saved.renamePrompt'), t('diagram:saved.save'), {
      inputValue: uniqueName(names, t('diagram:saved.defaultName')), confirmButtonText: t('common:save'), cancelButtonText: t('common:cancel'),
      inputValidator: (v) => !!v?.trim() || t('core:actions.nameRequired'),
    }));
  } catch { return; }
  try {
    const d = await conns.saveDiagram({ id: '', connection_id: cid, database: db, name: value.trim(), layout: layoutDoc(), created_at: '', updated_at: '' });
    saved.value = d;
    lastSaved = JSON.stringify(layoutDoc());
    const mine = tabs.tabs.find((x) => x.id === props.tab.id);
    if (mine?.kind === 'diagram') mine.diagramId = d.id;
    tabs.persist();
    ElMessage.success(t('diagram:saved.saved', { name: d.name }));
  } catch (e) { ElMessage.error(errorMessage(e)); }
}
</script>

<template>
  <div class="dt">
    <ConnectionState v-if="connBlocked" :connection-id="tab.connectionId" @retry="load" />
    <div v-if="gone" class="nm-content">
      <el-alert type="warning" :title="$t('diagram:saved.gone')" :closable="false" />
    </div>
    <div v-else-if="loading" class="dt-busy">
      <el-icon class="is-loading" :size="22"><ei-loading /></el-icon>
      <span>{{ $t('diagram:tab.reading') }}</span>
      <span v-if="elapsed >= 2" class="dt-time">{{ elapsed }} s</span>
    </div>
    <div v-else-if="error || drawError" class="nm-content">
      <el-alert type="error" :title="error ?? $t('diagram:tab.drawFailed', { error: drawError })" :closable="false" />
      <el-button style="margin-top: 10px" @click="retry">{{ $t('common:retry') }}</el-button>
    </div>
    <DatabaseDiagram
      v-else-if="schema"
      :key="canvasKey"
      ref="diagramRef"
      :schema="shown"
      :title="saved?.name || tab.database || conns.byId(tab.connectionId)?.name"
      :initial-positions="startPositions"
      :initial-view="startView"
      :notes="notes"
      :edit="editProps"
      :marks="marks"
      @open-table="openTable"
      @export-svg="exportSvg"
      @export-png="exportPng"
      @layout="onLayout"
      @view-change="onView"
      @note="onNote"
      @edit-table="editTable"
      @add-table="newTable"
      @draw-relation="onDrawRelation"
      @delete-table="onDeleteTable"
      @delete-column="onDeleteColumn"
      @delete-relation="onDeleteRelation"
    >
      <template #actions>
        <el-popover trigger="click" placement="bottom-end" :width="300" popper-class="dt-tables-pop">
          <template #reference>
            <el-button size="small">
              <el-icon><ei-finished /></el-icon>&nbsp;{{ $t('diagram:saved.tables') }}
              <span class="dt-count">{{ shown.length }}/{{ schema.length }}</span>
            </el-button>
          </template>
          <div class="dt-tables">
            <el-input v-model="tablesFilter" size="small" clearable :placeholder="$t('diagram:toolbar.searchPlaceholder')" />
            <el-checkbox :model-value="layout.tables === null" @change="allTables">{{ $t('diagram:saved.allTables') }}</el-checkbox>
            <div class="dt-tables-list">
              <el-checkbox
                v-for="x in listed"
                :key="keyOf(x.schema, x.name)"
                :model-value="tableKeys.has(keyOf(x.schema, x.name))"
                @change="(v: unknown) => toggleTable(x, !!v)"
              >{{ label(x) }}</el-checkbox>
            </div>
          </div>
        </el-popover>
        <el-button v-if="!saved" size="small" @click="saveAs">
          <el-icon><ei-folder-add /></el-icon>&nbsp;{{ $t('diagram:saved.save') }}
        </el-button>
        <el-button size="small" :title="$t('diagram:snapshot.title')" @click="saveSnapshot">
          <el-icon><ei-camera /></el-icon>&nbsp;{{ $t('diagram:snapshot.save') }}
        </el-button>
        <el-button v-if="editing" size="small" @click="newTable()">
          <el-icon><ei-plus /></el-icon>&nbsp;{{ $t('diagram:edit.newTable') }}
        </el-button>
        <el-button
          v-if="editGate !== 'unsupported'"
          size="small"
          :type="editing ? 'primary' : undefined"
          :disabled="editGate === 'readOnly'"
          :title="editGate === 'readOnly' ? $t('diagram:edit.readOnly') : undefined"
          @click="toggleEdit"
        >
          <el-icon><ei-edit-pen /></el-icon>&nbsp;{{ editing ? $t('diagram:edit.done') : $t('diagram:edit.toggle') }}
        </el-button>
      </template>
      <template #bar>
        <div v-if="changes.length" class="dt-changes">
          <el-icon><ei-edit-pen /></el-icon>
          <span>{{ $t('diagram:edit.changes', { count: changes.length }) }}</span>
          <div class="nm-spacer" />
          <el-button size="small" :disabled="review.loading" @click="discard">{{ $t('diagram:edit.discard') }}</el-button>
          <el-button size="small" type="primary" :loading="review.loading" @click="viewScript">
            <el-icon v-if="!review.loading"><ei-view /></el-icon>&nbsp;{{ $t('diagram:edit.viewScript') }}
          </el-button>
        </div>
      </template>
    </DatabaseDiagram>
    <el-drawer v-model="panel.open" direction="rtl" size="760px" destroy-on-close :with-header="false" class="dt-panel">
      <TableDesignerView
        v-if="panel.open && driver?.designer"
        :connection-id="tab.connectionId"
        :database="tab.database"
        :spec="driver.designer"
        :schemas="schemaNames"
        :existing-tables="existing"
        :language="driver.language"
        :dialect="driver.dialect"
        :initial="panel.initial"
        :base="panel.base"
        :alter="panel.alter"
        draft
        :resolve-rename="null"
        :rename-blocked="$t('diagram:edit.renameBlocked')"
        @apply="onApply"
        @open-script="openScript"
        @close="panel.open = false"
      />
    </el-drawer>
    <SyncReviewDialog
      v-if="driver"
      v-model:open="review.open"
      :script="review.script"
      :where="where"
      :language="driver.language"
      :dialect="driver.dialect"
      :sep="driver.script_separator"
      :running="review.running"
      :error="review.error"
      :lost="review.lost"
      :stale="review.stale"
      :not-run="review.notRun"
      @run="runReview"
      @open-script="openScript"
    />
    <RunConfirmDialog
      v-if="prodAsk"
      v-model:open="prodOpen"
      mode="production"
      :where="prodAsk.where"
      :rows="prodAsk.rows"
      @answer="answerProduction"
    />
    <DiagramRelationDialog
      v-model:open="relation.open"
      :from="relation.from ? colText(relation.from) : ''"
      :to="relation.to ? colText(relation.to) : ''"
      :name="relation.name"
      :warnings="relation.warnings"
      :limit="nameMax"
      @confirm="onRelation"
    />
  </div>
</template>

<style scoped>
.dt { display: flex; flex-direction: column; height: 100%; min-height: 0; }
.dt > :deep(*) { flex: 1; min-height: 0; }
.dt-busy { display: flex; flex-direction: column; align-items: center; justify-content: center; gap: 10px; color: var(--nm-text-dim); font-size: 13px; }
.dt-time { font-variant-numeric: tabular-nums; font-size: 12px; opacity: 0.7; }
.dt-count { margin-left: 6px; font-size: 11px; color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.dt-tables { display: flex; flex-direction: column; gap: 6px; }
.dt-tables-list { display: flex; flex-direction: column; max-height: 320px; overflow: auto; }
.dt-tables-list :deep(.el-checkbox) { height: 24px; margin-right: 0; }
.dt-changes {
  flex-shrink: 0; display: flex; align-items: center; gap: 8px; padding: 4px 12px; font-size: 12.5px; color: var(--nm-text-strong);
  background: color-mix(in srgb, var(--nm-git-modified) 12%, var(--ide-editor)); border-bottom: 1px solid var(--nm-border-soft);
}
.dt-changes .el-icon { color: var(--nm-git-modified); }
</style>
<style>
/* The confirmations' lists of relations (ElMessageBox renders outside the tab). */
.dt-confirm p { margin: 0 0 6px; }
.dt-confirm ul { margin: 0; padding-left: 18px; }
.dt-confirm code { font-size: 11.5px; word-break: break-all; }
.dt-panel .el-drawer__body { padding: 0; }
</style>
