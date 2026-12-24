<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { save } from '@tauri-apps/plugin-dialog';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { logsApi, type LogEntry, type LogFile, type LogLevel } from '../api/logs';
import { formatBytes } from '../composables/updates';
import { locale } from '../i18n';
import {
  LEVELS, capEntries, copyText, driverSources, filterEntries, mergeNewer, mergeOlder, rangeOffsets, shownMessage, type LogFilter,
} from '../composables/logViewer';

// Configuración › Logs: DBine's own log files inside the app, for support
// (docs/troubleshooting.md). Rust reads the file in pages from its end
// (commands/logs.rs); follow mode polls for what was appended while this
// section is open. The filters work over what is loaded; "Exportar…" saves
// the whole file, not what the screen holds.

const { t } = useTranslation();

const files = ref<LogFile[]>([]);
const file = ref('');
/** In the file's order, oldest first. */
const entries = ref<LogEntry[]>([]);
/** The first byte held: "Cargar anteriores" reads the page that ends here. */
const start = ref(0);
/** The byte after the last one held: follow mode reads from here. */
const end = ref(0);
const loading = ref(false);
const loadError = ref('');
const follow = ref(true);
const filter = reactive<LogFilter>({ level: 'trace', text: '', source: 'all' });
const selected = ref(new Set<number>());
let anchor: number | null = null;

/** Rows drawn at a time; "Mostrar más" draws the next ones. */
const STEP = 400;
const drawn = ref(STEP);

const shown = computed(() => filterEntries(entries.value, filter).reverse());
const visible = computed(() => shown.value.slice(0, drawn.value));
const drivers = computed(() => driverSources(entries.value));

/** Bumped when the file changes, so a late answer for the previous one is dropped. */
let generation = 0;

async function loadFiles() {
  try {
    files.value = await logsApi.list();
    if (!files.value.some((f) => f.name === file.value)) file.value = files.value[0]?.name ?? '';
  } catch (e) {
    loadError.value = errorMessage(e);
  }
}

async function loadTail() {
  const gen = ++generation;
  entries.value = [];
  selected.value = new Set();
  anchor = null;
  drawn.value = STEP;
  loadError.value = '';
  if (!file.value) return;
  loading.value = true;
  try {
    const page = await logsApi.page(file.value);
    if (gen !== generation) return;
    entries.value = page.entries;
    start.value = page.start;
    end.value = page.end;
  } catch (e) {
    if (gen === generation) loadError.value = errorMessage(e);
  } finally {
    if (gen === generation) loading.value = false;
  }
}

async function loadOlder() {
  if (start.value <= 0 || loading.value) return;
  const gen = generation;
  loading.value = true;
  try {
    const page = await logsApi.page(file.value, start.value);
    if (gen !== generation) return;
    if (page.reset) return void loadTail();
    entries.value = mergeOlder(page.entries, entries.value);
    start.value = page.start;
    drawn.value = Math.max(drawn.value, shown.value.length);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    if (gen === generation) loading.value = false;
  }
}

// -- follow mode: polled while the section is open ------------------------------------
const POLL_MS = 1500;
let timer: ReturnType<typeof setTimeout> | undefined;
let alive = true;
/** Polls between two reads of the file list (about 30 s). */
const LIST_EVERY = 20;
let polls = 0;

/** A new day's file: following the file in use moves on to it. */
async function refreshFiles() {
  const wasCurrent = files.value.find((f) => f.name === file.value)?.current;
  await loadFiles();
  const now = files.value[0];
  if (wasCurrent && follow.value && now && now.name !== file.value) file.value = now.name;
}

async function poll() {
  timer = undefined;
  if (!alive || !follow.value || !file.value || loading.value) return schedule();
  if (++polls % LIST_EVERY === 0) {
    const was = file.value;
    await refreshFiles();
    // Another file: its tail is loading (the `file` watcher).
    if (file.value !== was) return schedule();
  }
  const gen = generation;
  try {
    const page = await logsApi.since(file.value, end.value);
    if (gen !== generation || !alive) return schedule();
    if (page.reset) {
      await loadTail();
    } else if (page.end > end.value) {
      const capped = capEntries(mergeNewer(entries.value, page.entries), start.value);
      entries.value = capped.entries;
      start.value = capped.start;
      end.value = page.end;
      const f = files.value.find((x) => x.name === file.value);
      if (f) f.size = page.size;
    }
  } catch {
    // The file went away (a new day's file, a cleanup): the list says so.
    await loadFiles();
  }
  schedule();
}
function schedule() {
  if (alive && !timer) timer = setTimeout(poll, POLL_MS);
}

onMounted(async () => {
  await loadFiles();
  await loadTail();
  schedule();
});
onBeforeUnmount(() => {
  alive = false;
  clearTimeout(timer);
  timer = undefined;
});
watch(file, (n, o) => { if (o && n !== o) loadTail(); });
watch(() => [filter.level, filter.text, filter.source], () => { drawn.value = STEP; });

// -- selection and copy ---------------------------------------------------------------
function onRow(e: LogEntry, ev: MouseEvent) {
  // Dragging over the text selects text, not rows.
  const sel = window.getSelection();
  if (sel && !sel.isCollapsed) return;
  const next = new Set(ev.metaKey || ev.ctrlKey ? selected.value : []);
  if (ev.shiftKey && anchor !== null) {
    for (const o of rangeOffsets(shown.value, anchor, e.offset)) next.add(o);
  } else if (ev.metaKey || ev.ctrlKey) {
    if (next.has(e.offset)) next.delete(e.offset);
    else next.add(e.offset);
    anchor = e.offset;
  } else {
    if (!(selected.value.size === 1 && selected.value.has(e.offset))) next.add(e.offset);
    anchor = e.offset;
  }
  selected.value = next;
}

/** Shift+click picks a range of rows, not of text. */
function noTextRange(ev: MouseEvent) {
  if (ev.shiftKey) ev.preventDefault();
}

async function copySelected() {
  const text = copyText(entries.value, selected.value);
  if (!text) return;
  try {
    await navigator.clipboard.writeText(text);
    ElMessage.success(t('logs:copied'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

function onKey(ev: KeyboardEvent) {
  if (!(ev.metaKey || ev.ctrlKey)) return;
  const k = ev.key.toLowerCase();
  if (k === 'c' && selected.value.size && window.getSelection()?.isCollapsed !== false) {
    ev.preventDefault();
    copySelected();
  } else if (k === 'a') {
    ev.preventDefault();
    selected.value = new Set(shown.value.map((e) => e.offset));
  }
}

// -- export and folder ----------------------------------------------------------------
async function exportLogs(which: 'file' | 'all') {
  const today = new Date().toISOString().slice(0, 10);
  const path = await save({
    title: t('logs:exportTitle'),
    defaultPath: which === 'file' ? file.value : `dbine-logs-${today}.zip`,
    filters: which === 'all' ? [{ name: 'ZIP', extensions: ['zip'] }] : undefined,
  });
  if (!path) return;
  try {
    await logsApi.export(path, which === 'file' ? file.value : undefined);
    ElMessage.success(t('logs:exported'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

function openFolder() {
  logsApi.openFolder().catch((e) => ElMessage.error(errorMessage(e)));
}

// -- display --------------------------------------------------------------------------
const dateFmt = computed(() => new Intl.DateTimeFormat(locale(), {
  month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
}));
/** Local time, to the second; the file's UTC timestamp is the row's tooltip. */
function when(ts: string | null): string {
  if (!ts) return '';
  const d = new Date(ts.replace(/(\.\d{3})\d+/, '$1'));
  return Number.isNaN(d.getTime()) ? ts : dateFmt.value.format(d);
}
function fileLabel(f: LogFile): string {
  const date = f.modified ? new Date(f.modified).toLocaleString(locale()) : '';
  const now = f.current ? ` · ${t('logs:current')}` : '';
  return `${f.name} — ${formatBytes(f.size)} · ${date}${now}`;
}
function sourceLabel(s: string): string {
  if (s === 'ui') return t('logs:sources.ui');
  if (s.startsWith('driver:')) return s.slice('driver:'.length);
  if (s === 'driver') return t('logs:sources.driver');
  return '';
}
const rest = (e: LogEntry) => e.raw.split('\n').slice(1).join('\n');
const levels: readonly LogLevel[] = LEVELS;
</script>

<template>
  <div class="lg">
    <h3>{{ $t('logs:nav') }}</h3>
    <p class="lg-muted">{{ $t('logs:help') }}</p>

    <div class="lg-bar">
      <el-select v-model="file" size="small" class="lg-file" :aria-label="$t('logs:file')" :placeholder="$t('logs:noFiles')">
        <el-option v-for="f in files" :key="f.name" :value="f.name" :label="fileLabel(f)" />
      </el-select>
      <el-button size="small" :title="$t('common:refresh')" :aria-label="$t('common:refresh')" @click="loadFiles().then(loadTail)">
        <el-icon><ei-refresh /></el-icon>
      </el-button>
      <el-dropdown trigger="click" :disabled="!files.length" @command="exportLogs">
        <el-button size="small"><el-icon><ei-download /></el-icon>&nbsp;{{ $t('logs:export') }}</el-button>
        <template #dropdown>
          <el-dropdown-menu>
            <el-dropdown-item command="file" :disabled="!file">{{ $t('logs:exportFile') }}</el-dropdown-item>
            <el-dropdown-item command="all">{{ $t('logs:exportAll') }}</el-dropdown-item>
          </el-dropdown-menu>
        </template>
      </el-dropdown>
      <el-button size="small" @click="openFolder"><el-icon><ei-folder-opened /></el-icon>&nbsp;{{ $t('logs:openFolder') }}</el-button>
    </div>

    <div class="lg-bar">
      <el-select v-model="filter.level" size="small" class="lg-level" :aria-label="$t('logs:level')">
        <el-option v-for="l in levels" :key="l" :value="l" :label="$t(`logs:levels.${l}`)" />
      </el-select>
      <el-select v-model="filter.source" size="small" class="lg-source" :aria-label="$t('logs:source')">
        <el-option value="all" :label="$t('logs:sources.all')" />
        <el-option value="app" :label="$t('logs:sources.app')" />
        <el-option value="ui" :label="$t('logs:sources.ui')" />
        <el-option value="driver" :label="$t('logs:sources.driver')" />
        <el-option v-for="d in drivers" :key="d" :value="d" :label="sourceLabel(d)" />
      </el-select>
      <el-input v-model="filter.text" size="small" clearable class="lg-text" :placeholder="$t('logs:search')" :aria-label="$t('logs:search')" />
      <el-tooltip :content="$t('logs:followHint')" placement="top">
        <el-checkbox v-model="follow" size="small">{{ $t('logs:follow') }}</el-checkbox>
      </el-tooltip>
      <el-button size="small" :disabled="!selected.size" @click="copySelected">
        <el-icon><ei-copy-document /></el-icon>&nbsp;{{ $t('logs:copySelected') }}
      </el-button>
    </div>

    <p v-if="loadError" class="lg-error">{{ loadError }}</p>
    <div v-loading="loading && !entries.length" class="lg-list" tabindex="0" :aria-label="$t('logs:nav')" @keydown="onKey">
      <div
        v-for="e in visible"
        :key="e.offset"
        class="lg-row"
        :class="[e.level ?? 'cont', { on: selected.has(e.offset) }]"
        :title="e.ts ?? undefined"
        @mousedown="noTextRange"
        @click="onRow(e, $event)"
      >
        <div class="lg-head">
          <span class="lg-ts">{{ when(e.ts) }}</span>
          <span v-if="e.level" class="lg-lvl">{{ e.level.toUpperCase() }}</span>
          <span v-if="sourceLabel(e.source)" class="lg-src">{{ sourceLabel(e.source) }}</span>
          <span v-if="e.target && e.source === 'app'" class="lg-target">{{ e.target }}</span>
          <span class="lg-msg">{{ shownMessage(e) }}</span>
        </div>
        <pre v-if="rest(e)" class="lg-more">{{ rest(e) }}</pre>
      </div>
      <p v-if="!loading && !entries.length && !loadError" class="lg-muted lg-empty">{{ files.length ? $t('logs:emptyFile') : $t('logs:noFiles') }}</p>
      <p v-else-if="entries.length && !shown.length" class="lg-muted lg-empty">{{ $t('logs:noMatch') }}</p>
      <div class="lg-foot">
        <el-button v-if="visible.length < shown.length" size="small" link type="primary" @click="drawn += STEP">{{ $t('logs:showMore') }}</el-button>
        <el-button v-else-if="start > 0" size="small" link type="primary" :loading="loading" @click="loadOlder">{{ $t('logs:loadOlder') }}</el-button>
        <span v-else-if="entries.length" class="lg-muted">{{ $t('logs:atStart') }}</span>
      </div>
    </div>
    <p class="lg-muted lg-hint">
      {{ $t('logs:selectHint') }}
      <template v-if="selected.size"> · {{ $t('logs:selected', { count: selected.size }) }}</template>
    </p>
  </div>
</template>

<style scoped>
.lg h3 { margin: 0 0 4px; font-size: 16px; color: var(--nm-text-strong); }
.lg-muted { color: var(--nm-text-dim); font-size: 12.5px; line-height: 1.5; margin: 0 0 10px; }
.lg-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; margin-bottom: 8px; }
.lg-bar :deep(.el-button + .el-button) { margin-left: 0; }
.lg-file { flex: 1; min-width: 260px; }
.lg-level { width: 190px; }
.lg-source { width: 190px; }
.lg-text { flex: 1; min-width: 160px; }
.lg-error { font-size: 12px; color: var(--nm-danger); margin: 4px 0; }
.lg-list {
  height: calc(70vh - 260px); min-height: 220px; overflow: auto; border: 1px solid var(--nm-border); border-radius: 4px;
  font-family: var(--nm-mono, ui-monospace, SFMono-Regular, Menlo, monospace); font-size: 11.5px; line-height: 1.45; outline: none;
}
.lg-list:focus-visible { border-color: var(--el-color-primary); }
.lg-row { padding: 2px 8px; border-bottom: 1px solid color-mix(in srgb, var(--nm-border) 50%, transparent); cursor: default; user-select: text; }
.lg-row:hover { background: var(--ide-hover); }
.lg-row.on { background: var(--ide-selection); }
.lg-head { display: flex; gap: 8px; align-items: baseline; min-width: 0; }
.lg-ts { flex: none; color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.lg-lvl { flex: none; width: 40px; font-weight: 600; }
.lg-src { flex: none; color: var(--el-color-primary); }
.lg-target { flex: none; max-width: 30%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--nm-text-dim); }
.lg-msg { min-width: 0; white-space: pre-wrap; word-break: break-word; color: var(--nm-text); }
.lg-more { margin: 2px 0 2px 16px; white-space: pre-wrap; word-break: break-word; color: var(--nm-text-dim); font: inherit; }
.lg-row.error .lg-lvl { color: var(--nm-danger); }
.lg-row.warn .lg-lvl { color: var(--nm-warn-fg, var(--nm-warning)); }
.lg-row.info .lg-lvl { color: var(--nm-success); }
.lg-row.debug .lg-lvl, .lg-row.trace .lg-lvl { color: var(--nm-text-dim); }
.lg-row.error .lg-msg { color: var(--nm-text-strong); }
.lg-row.cont .lg-msg { color: var(--nm-text-dim); }
.lg-empty { padding: 12px; margin: 0; }
.lg-foot { padding: 6px 8px; text-align: center; }
.lg-hint { margin: 6px 0 0; font-size: 12px; }
</style>
