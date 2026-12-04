<script setup lang="ts">
import { computed, onMounted, onUnmounted, reactive, ref, shallowRef } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import { useTranslation } from 'i18next-vue';
import { ElMessageBox } from 'element-plus';
import ConnectionState from './ConnectionState.vue';
import { api, errorMessage } from '../api/client';
import type { ObjectRef, SkippedTable, ValueHit, ValueKind, ValueMatch, ValueSearchProgress, ValueSearchResult } from '../api/types';
import { tb } from '../i18n/backend';
import { useConnectionGate } from '../composables/connectionGate';
import { openFiltered } from '../composables/fkJump';
import { describe, type FilterState } from '../composables/gridFilter';
import { isProdConnection } from '../composables/tags';
import { ALL_KINDS, DEFAULT_FORM, groupHits, hitFilters, markValue, readyToSearch, searchArgs, startSearch, statusNotes, type ValueForm } from '../composables/valueSearch';
import { useConnectionsStore } from '../stores/connections';
import { useTabsStore, type SearchTab } from '../stores/tabs';

// "Buscar en la base › Datos" (docs/search.md): a value in the data of every
// table in scope. `search_values` runs on its own read-only session, one
// query per table with a time limit each; hits arrive table by table
// ("value-search-progress") and the search can be cancelled. A click opens
// the table filtered on the hit (FK-jump's `openFiltered`).

const props = defineProps<{ tab: SearchTab }>();
const { t } = useTranslation();
const conns = useConnectionsStore();
const tabs = useTabsStore();
const { blocked: connBlocked, ensure: ensureConnection } = useConnectionGate(() => props.tab.connectionId);

const form = reactive<ValueForm>({ ...DEFAULT_FORM, kinds: [...DEFAULT_FORM.kinds], schemas: [] });
/** Engines with key search (Redis, etcd…) search their keys' values: no schemas, tables or column kinds. */
const keySearch = computed(() => !!conns.driverOf(props.tab.connectionId)?.key_search);
/** null: the driver doesn't list schemas. */
const schemaOptions = ref<string[] | null>(null);

const MODES: [ValueMatch, string][] = [['exact', 'search:matchExact'], ['contains', 'search:matchContains'], ['starts_with', 'search:matchStarts']];
const KIND_LABELS: Record<ValueKind, string> = { text: 'search:kindText', number: 'search:kindNumber', date: 'search:kindDate', uuid: 'search:kindUuid', json: 'search:kindJson' };

const hits = shallowRef<ValueHit[]>([]);
const skipped = shallowRef<SkippedTable[]>([]);
const capped = shallowRef<ObjectRef[]>([]);
const result = ref<ValueSearchResult | null>(null);
const error = ref<string | null>(null);
const running = ref(false);
const progress = ref<{ done: number; total: number } | null>(null);
let searchId = '';
let unlisten: UnlistenFn | null = null;
/** The form the shown results were searched with (marks and clicks follow it, not later edits). */
let ran: ValueForm = { ...DEFAULT_FORM };

const groups = computed(() => groupHits(hits.value, capped.value));
const canSearch = computed(() => !!form.value.trim() && (keySearch.value || form.kinds.length > 0));
const notes = computed(() => (result.value ? statusNotes({ ...result.value, skipped: skipped.value, capped: capped.value }, keySearch.value) : []));
const found = computed(() => {
  const values = t('search:valuesFound', { count: hits.value.length });
  return keySearch.value ? values : `${values} ${t('search:inTables', { count: groups.value.length })}`;
});

onMounted(async () => {
  if (keySearch.value || !(await ensureConnection())) return;
  const list = await api.listSchemas(props.tab.connectionId, props.tab.database).catch(() => null);
  schemaOptions.value = list ? list.map((s) => s.name) : null;
});

/** Connecting or waiting on the production notice: a second Enter doesn't start another search. */
let preparing = false;
/** The tab is open: a search confirmed after it closed (the production notice was up) doesn't start. */
let alive = true;
/** Cancel was pressed for the search being started: it doesn't start. */
let stopRequested = false;

async function search() {
  if (!canSearch.value || running.value || preparing) return;
  preparing = true;
  try {
    if (!(await readyToSearch([ensureConnection, prodConfirmed], () => alive))) return;
  } finally {
    preparing = false;
  }
  running.value = true;
  stopRequested = false;
  searchId = `${props.tab.id}-values-${Date.now()}`;
  const id = searchId;
  const args = searchArgs(form, props.tab.connectionId, props.tab.database, id);
  ran = { ...form, value: args.value, kinds: [...form.kinds], schemas: [...form.schemas] };
  hits.value = [];
  skipped.value = [];
  capped.value = [];
  result.value = null;
  error.value = null;
  progress.value = null;
  unlisten?.();
  const attach = async () => {
    unlisten = await listen<ValueSearchProgress>('value-search-progress', (e) => {
      const p = e.payload;
      if (p.search_id !== id) return;
      if (p.hits.length) hits.value = hits.value.concat(p.hits);
      if (p.skipped) skipped.value = [...skipped.value, p.skipped];
      if (p.capped) capped.value = [...capped.value, p.capped];
      if (p.total) progress.value = { done: p.done, total: p.total };
    });
  };
  try {
    const r = (await startSearch(attach, () => api.searchValues(args), () => alive && !stopRequested)) ?? {
      hits: [], tables: 0, searched: 0, skipped: [], capped: [], truncated: false, cancelled: true,
    };
    // The final result is the authority (events can arrive after the reply).
    hits.value = r.hits;
    skipped.value = r.skipped;
    capped.value = r.capped;
    result.value = r;
  } catch (e) {
    error.value = errorMessage(e);
  } finally {
    running.value = false;
    unlisten?.();
    unlisten = null;
  }
}

/** On a production connection, a notice first: the search reads every table in scope. */
async function prodConfirmed(): Promise<boolean> {
  const conn = conns.byId(props.tab.connectionId);
  if (!isProdConnection(conn, props.tab.database)) return true;
  return ElMessageBox.confirm(t('search:valuesProdNotice', { connection: conn?.name ?? '' }), t('search:valuesProdTitle'), {
    type: 'warning', confirmButtonText: t('search:search'), cancelButtonText: t('common:cancel'),
  }).then(() => true, () => false);
}

function cancel() {
  if (!running.value) return;
  stopRequested = true;
  if (searchId) invoke('cancel_query', { args: { session_id: `search:${searchId}` } }).catch(() => {});
}
onUnmounted(() => {
  alive = false;
  cancel();
  unlisten?.();
});

/** The table's data, filtered on the hit; a key opens as is. */
function openHit(hit: ValueHit) {
  const filters = keySearch.value ? null : hitFilters(hit, ran);
  if (!filters) {
    tabs.openObject(props.tab.connectionId, props.tab.database, hit.table, 'data');
    return;
  }
  const state: Record<string, FilterState> = {};
  for (const f of filters) state[f.column] = { text: describe(f), filters: [f] };
  void openFiltered(props.tab.connectionId, props.tab.database, hit.table, state);
}

/** The table's data with no filter. */
function openTable(table: ObjectRef) {
  if (keySearch.value) tabs.openObject(props.tab.connectionId, props.tab.database, table, 'data');
  else void openFiltered(props.tab.connectionId, props.tab.database, table, {});
}

const marks = new WeakMap<ValueHit, string>();
/** The value with the searched text marked. JSON is searched as contains;
 *  a date's text starts with the searched day or minute. */
function marked(h: ValueHit): string {
  let s = marks.get(h);
  if (s === undefined) {
    const mode: ValueMatch = h.kind === 'json' ? 'contains' : h.kind === 'date' ? 'starts_with' : ran.mode;
    s = markValue(h.value, { ...ran, mode });
    marks.set(h, s);
  }
  return s;
}

const tableName = (r: ObjectRef) => (r.schema ? `${r.schema}.${r.name}` : r.name || '*');
</script>

<template>
  <div class="vs">
    <header class="vs-head">
      <slot name="mode" />
      <el-input v-model="form.value" :placeholder="$t('search:valuePlaceholder')" clearable class="vs-input" @keydown.enter.prevent="search">
        <template #prefix><el-icon><ei-search /></el-icon></template>
      </el-input>
      <el-button v-if="!running" type="primary" :disabled="!canSearch" @click="search">{{ $t('search:search') }}</el-button>
      <el-button v-else @click="cancel">{{ $t('common:cancel') }}</el-button>
    </header>
    <ConnectionState v-if="connBlocked" :connection-id="tab.connectionId" @retry="search" />
    <div class="vs-opts">
      <el-select v-model="form.mode" size="small" class="vs-mode">
        <el-option v-for="[m, label] in MODES" :key="m" :value="m" :label="$t(label)" />
      </el-select>
      <el-checkbox v-model="form.caseSensitive" size="small">{{ $t('search:caseSensitive') }}</el-checkbox>
      <template v-if="!keySearch">
        <el-select v-if="schemaOptions" v-model="form.schemas" multiple collapse-tags clearable filterable size="small" :placeholder="$t('search:allSchemas')" class="vs-schemas">
          <el-option v-for="s in schemaOptions" :key="s" :value="s" :label="s" />
        </el-select>
        <el-input v-model="form.tableFilter" size="small" clearable :placeholder="$t('search:tableFilter')" class="vs-filter" @keydown.enter.prevent="search" />
        <el-checkbox-group v-model="form.kinds" size="small" class="vs-kinds">
          <el-checkbox v-for="k in ALL_KINDS" :key="k" :value="k">{{ $t(KIND_LABELS[k]) }}</el-checkbox>
        </el-checkbox-group>
      </template>
      <el-input v-else v-model="form.keyPattern" size="small" clearable :placeholder="$t('search:keyPattern')" class="vs-filter" @keydown.enter.prevent="search" />
      <label class="vs-num">
        <span>{{ $t('search:maxPerTable') }}</span>
        <el-input-number v-model="form.maxPerTable" :min="1" :max="1000" size="small" controls-position="right" />
      </label>
      <label class="vs-num">
        <span>{{ $t('search:timePerTable') }}</span>
        <el-input-number v-model="form.timeLimitS" :min="1" :max="600" size="small" controls-position="right" />
      </label>
    </div>

    <div class="vs-status">
      <template v-if="running">
        <el-icon class="is-loading"><ei-loading /></el-icon>
        <span v-if="progress">{{ $t('search:tablesProgress', { done: progress.done, total: progress.total }) }}</span>
        <span v-else>{{ $t('search:starting') }}</span>
        <span v-if="hits.length" class="vs-found">· {{ found }}</span>
      </template>
      <template v-else-if="result">
        <span v-if="hits.length">{{ found }}</span>
        <span v-else>{{ $t('search:valuesNone') }}</span>
        <span v-for="n in notes" :key="n" class="vs-warn">· {{ $t(n, { count: skipped.length }) }}</span>
      </template>
    </div>
    <el-alert v-if="error" type="error" :title="error" :closable="false" show-icon class="vs-alert" />

    <div class="vs-results">
      <div v-for="g in groups" :key="g.key" class="vs-group">
        <button class="vs-table" @click="openTable(g.table)">
          <span class="vs-name"><span v-if="g.table.schema" class="nm-muted">{{ g.table.schema }}.</span>{{ g.table.name }}</span>
          <span class="vs-count">{{ g.capped ? $t('search:capped', { count: g.hits.length }) : g.hits.length }}</span>
        </button>
        <button v-for="(h, i) in g.hits" :key="i" class="vs-hit" @click="openHit(h)">
          <span class="vs-col">{{ h.column }}</span>
          <!-- eslint-disable-next-line vue/no-v-html -->
          <code v-html="marked(h)" />
        </button>
      </div>
      <div v-if="skipped.length" class="vs-skipped">
        <div v-for="(s, i) in skipped" :key="i" class="vs-skip" :title="tb(s.message)">
          <span class="vs-name">{{ tableName(s.table) }}</span>
          <span class="vs-warn">{{ s.reason === 'time' ? $t('search:skippedTime') : $t('search:skippedError') }}</span>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.vs { display: flex; flex-direction: column; flex: 1; min-height: 0; gap: 8px; }
.vs-head { display: flex; gap: 8px; align-items: center; }
.vs-head .el-button { margin: 0; }
.vs-input { flex: 1; max-width: 640px; }
.vs-opts { display: flex; flex-wrap: wrap; align-items: center; gap: 6px 14px; }
.vs-opts .el-checkbox { margin-right: 0; }
.vs-mode { width: 130px; }
.vs-schemas { width: 200px; }
.vs-filter { width: 170px; }
.vs-kinds { display: flex; flex-wrap: wrap; gap: 0 12px; }
.vs-num { display: inline-flex; align-items: center; gap: 6px; font-size: 12px; color: var(--nm-text-dim); }
.vs-num .el-input-number { width: 96px; }
.vs-status { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--nm-text-dim); min-height: 18px; }
.vs-found { color: var(--nm-text); }
.vs-warn { color: var(--nm-warning); }
.vs-alert { width: auto; }
.vs-results { flex: 1; overflow: auto; border-top: 1px solid var(--nm-border-soft); padding-top: 6px; }
.vs-group { margin-bottom: 6px; }
.vs-table, .vs-hit {
  display: flex; align-items: center; gap: 8px; width: 100%; border: 0; background: none; cursor: pointer;
  font: inherit; color: var(--nm-text); text-align: left; padding: 3px 6px; border-radius: 3px;
}
.vs-table:hover, .vs-hit:hover { background: var(--ide-hover); }
.vs-table { font-size: 12.5px; }
.vs-name { color: var(--nm-text-strong); }
.vs-count { font-size: 11px; color: var(--nm-text-dim); }
.vs-hit { padding-left: 22px; font-size: 12px; }
.vs-col { min-width: 120px; max-width: 220px; flex-shrink: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--nm-text-dim); font-family: var(--nm-mono); font-size: 11.5px; }
.vs-hit code { font-family: var(--nm-mono); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; color: var(--nm-text); }
.vs-hit code :deep(mark) { background: color-mix(in srgb, var(--nm-warning) 40%, transparent); color: inherit; border-radius: 2px; }
.vs-skipped { margin-top: 8px; padding-top: 6px; border-top: 1px dashed var(--nm-border-soft); }
.vs-skip { display: flex; align-items: center; gap: 8px; font-size: 12px; padding: 2px 6px; cursor: default; }
</style>
