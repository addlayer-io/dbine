<script setup lang="ts">
import ConnectionState from '../components/ConnectionState.vue';
import { useConnectionGate } from '../composables/connectionGate';
import { computed, onErrorCaptured, onMounted, onUnmounted, reactive, ref, shallowRef } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'i18next-vue';
import { ElMessage, ElMessageBox } from 'element-plus';
import { errorKind, errorMessage } from '../api/client';
import type { TableSchema } from '../api/schema-types';
import { savedDiagramsApi, type DiagramLayout, type DiagramView, type SavedDiagram } from '../api/savedDiagrams';
import DatabaseDiagram from '../components/DatabaseDiagram.vue';
import { saveBinaryFile, saveTextFile } from '../composables/files';
import {
  emptyLayout, keyOf, noteList, noteMap, positionList, positionMap, readLayout, uniqueName, visibleTables, type Pos,
} from '../composables/diagramLayout';
import { diagramSaves } from '../composables/savedDiagrams';
import { dbKey, useConnectionsStore } from '../stores/connections';
import { useTabsStore, type DiagramTab } from '../stores/tabs';

// The ER diagram tab: loads the database structure (tables, keys, foreign
// keys, indexes) through the driver and draws it. A saved diagram
// (docs/er-diagram.md) keeps the tables it shows, where, the zoom and a note
// per table, saved a second after each change; the database's own diagram
// keeps them while the tab is open and "Guardar diagrama…" saves them.

const props = defineProps<{ tab: DiagramTab }>();
const conns = useConnectionsStore();
// Connects first: <ConnectionState> shows "Conectando…", or the error with
// "Ver qué pasa…" and "Reintentar", instead of an empty view.
const { blocked: connBlocked, ensure: ensureConnection } = useConnectionGate(() => props.tab.connectionId);
const tabs = useTabsStore();
const { t } = useTranslation();

/** Every table of the database. */
const schema = ref<TableSchema[] | null>(null);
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

/** The tables the canvas shows: all, or the diagram's subset. */
const shown = computed(() => visibleTables(schema.value ?? [], layout.tables));

function openTable(x: { schema: string | null; name: string }) {
  const kind = schema.value?.find((s) => s.schema === x.schema && s.name === x.name)?.kind ?? 'table';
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

/** Save now what's pending (a saved diagram only). */
function flush(): Promise<unknown> {
  clearTimeout(saveTimer);
  saveTimer = undefined;
  const d = saved.value;
  if (!d) return Promise.resolve();
  const doc = layoutDoc();
  const text = JSON.stringify(doc);
  if (text === lastSaved) return Promise.resolve();
  // Deleted meanwhile (here or in another window): don't bring it back.
  const list = conns.diagrams[dbKey(d.connection_id, d.database)];
  if (list?.status === 'ready' && !list.items.some((x) => x.id === d.id)) return Promise.resolve();
  lastSaved = text;
  // The store's copy has the current name (a rename in the explorer).
  const p = conns.saveDiagram({ ...(conns.diagramById(d.id) ?? d), layout: doc })
    .then((x) => { saved.value = x; })
    .catch((e) => { lastSaved = ''; ElMessage.error(errorMessage(e)); });
  diagramSaves.set(d.id, p);
  void p.finally(() => { if (diagramSaves.get(d.id) === p) diagramSaves.delete(d.id); });
  return p;
}
onUnmounted(() => { if (saveTimer) void flush(); });

function onLayout(p: Record<string, Pos>) {
  layout.positions = positionList(p);
  changed();
}
function onView(v: DiagramView) {
  const same = layout.view && layout.view.k === v.k && layout.view.x === v.x && layout.view.y === v.y;
  if (same) return;
  layout.view = { k: v.k, x: v.x, y: v.y };
  changed();
}
const notes = computed(() => (saved.value ? noteMap(layout) : null));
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
  return (schema.value ?? []).filter((x) => !q || label(x).toLowerCase().includes(q));
});
function toggleTable(x: TableSchema, on: boolean) {
  const all = schema.value ?? [];
  const now = new Set(tableKeys.value);
  if (on) now.add(keyOf(x.schema, x.name));
  else now.delete(keyOf(x.schema, x.name));
  layout.tables = all.filter((s) => now.has(keyOf(s.schema, s.name))).map((s) => ({ schema: s.schema, name: s.name }));
  changed();
}
function allTables() {
  layout.tables = null;
  changed();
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
      :schema="shown"
      :title="saved?.name || tab.database || conns.byId(tab.connectionId)?.name"
      :initial-positions="startPositions"
      :initial-view="startView"
      :notes="notes"
      @open-table="openTable"
      @export-svg="exportSvg"
      @export-png="exportPng"
      @layout="onLayout"
      @view-change="onView"
      @note="onNote"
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
      </template>
    </DatabaseDiagram>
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
</style>
