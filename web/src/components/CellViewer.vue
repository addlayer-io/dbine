<script setup lang="ts">
import { computed, defineAsyncComponent, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { open } from '@tauri-apps/plugin-dialog';
import { locale, t } from '../i18n';
import type { Cell, ResultColumn, VectorMeta } from '../api/types';
import { cellsApi, type CellAddress } from '../api/cells';
import { errorKind, errorMessage } from '../api/client';
import { useSettingsStore } from '../stores/settings';
import { saveBinaryFile } from '../composables/files';
import { formatBytes } from '../composables/updates';
import { ELEMENT_NAMES, isDense, parseVector, vectorLines, vectorStats } from '../composables/vector';
import {
  TEXT_SHOWN, VIEWER_LIMIT_DEFAULT, VIEWER_LIMIT_KEY, bytesText, canSave, fileName, isCut, looksBinary, toBase64,
  viewerLimitBytes, viewsFor, type LoadMode, type ViewId,
} from '../composables/cellValue';
import CellHexView from './CellHexView.vue';
import CellImageView from './CellImageView.vue';
import CellXmlView from './CellXmlView.vue';

// A cell's full value. A vector (`vector`: its column's) shows its element
// type, dimensions, norm and range, and every number in rows with their
// positions; a sparse vector, its text as is. Any other value gets the views
// its content allows (composables/cellValue.ts): text, a JSON tree, XML,
// paged hex, and a picture for PNG, JPEG, GIF, WebP, BMP and SVG recognized
// by their bytes. A value the grid cut is read whole once, when the viewer
// opens, by its row's key (`address`, up to the limit in Settings › General);
// closing the viewer cancels the read. A PDF has no preview (it would need an
// unencrypted temporary file): "Guardar en archivo…" saves it, as any whole
// binary. "Cargar desde archivo…" replaces an editable value.

const props = defineProps<{
  title: string;
  value: Cell;
  vector?: VectorMeta | null;
  /** The column: its type tells binary from text. */
  column?: ResultColumn | null;
  /** Where the whole value is read when the grid's is cut; null: not readable (`noRead` says why). */
  address?: CellAddress | null;
  noRead?: string | null;
  /** "Cargar desde archivo…": how a file becomes the value, or why it can't; null: not editable. */
  load?: LoadMode | null;
}>();
const emit = defineEmits<{ close: []; load: [value: string, bytes: boolean] }>();

// JsonTreeView opens this viewer itself: imported when the JSON view shows.
const JsonTreeView = defineAsyncComponent(() => import('./JsonTreeView.vue'));
const settings = useSettingsStore();

// -- vectors (as they were: no views) ------------------------------------------------------------
/** A dense vector's numbers (null: not a vector, or not one that reads). */
const values = computed(() => (isDense(props.vector) ? parseVector(props.value) : null));
const stats = computed(() => (values.value ? vectorStats(values.value) : null));
const sparse = computed(() => !!props.vector?.sparse && typeof props.value === 'string');
const isVector = computed(() => !!values.value || sparse.value);
const fmt = (n: number) => n.toLocaleString(locale(), { maximumSignificantDigits: 6 });
const element = computed(() => (props.vector ? ELEMENT_NAMES[props.vector.element] : ''));
/** The column declares other dimensions than the value has. */
const declared = computed(() => (values.value && props.vector?.dims != null && props.vector.dims !== values.value.length ? props.vector.dims : null));

// -- the value and its whole read --------------------------------------------------------------
const type = computed(() => props.column?.type_name ?? '');
/** The value shown: the grid's, then the whole one read or a loaded file. */
const shown = ref<Cell>(props.value);
/** `shown` is only part of the value. */
const cut = ref(isCut(props.value, type.value));
const reading = ref(false);
const notice = ref<string | null>(null);
let requestId: string | null = null;
let closed = false;

onMounted(async () => {
  if (isVector.value || !cut.value) return;
  if (!props.address) {
    notice.value = t('results:viewer.cutWhy', { reason: props.noRead ?? t('results:viewer.reasons.noTable') });
    return;
  }
  const id = crypto.randomUUID();
  requestId = id;
  reading.value = true;
  const limit = viewerLimitBytes(settings.get<unknown>(VIEWER_LIMIT_KEY, VIEWER_LIMIT_DEFAULT));
  try {
    const reply = await cellsApi.value(props.address, id, limit);
    if (closed) return;
    if (!reply.found) {
      notice.value = t('results:viewer.gone');
    } else {
      shown.value = reply.value;
      cut.value = reply.truncated;
      if (reply.truncated) notice.value = t('results:viewer.limit', { size: formatBytes(limit) });
    }
  } catch (e) {
    if (!closed && errorKind(e) !== 'cancelled') notice.value = t('results:viewer.readFailed', { error: errorMessage(e) });
  } finally {
    if (requestId === id) requestId = null;
    reading.value = false;
  }
});
onBeforeUnmount(() => {
  closed = true;
  if (requestId) cellsApi.cancel(requestId).catch(() => {});
});

// -- views ------------------------------------------------------------------------------------
const info = computed(() => viewsFor(shown.value, type.value, cut.value));
const imageFailed = ref(false);
const views = computed(() => info.value.views.filter((v) => v !== 'image' || !imageFailed.value));
const view = ref<ViewId>(info.value.first);
const imageSize = ref<[number, number] | null>(null);
watch(info, (i) => {
  imageFailed.value = false;
  imageSize.value = null;
  view.value = i.first;
});
function onImageFailed() {
  imageFailed.value = true;
  if (view.value === 'image') view.value = 'hex';
}

/** The whole value as text: what Copiar copies (JSON pretty-printed, as before). */
const fullText = computed(() => {
  const v = shown.value;
  if (v === null) return 'NULL';
  if (typeof v !== 'string') return String(v);
  if (values.value) return vectorLines(values.value);
  if (info.value.first === 'json') {
    try { return JSON.stringify(JSON.parse(v), null, 2); } catch { /* not JSON */ }
  }
  return v;
});
/** A binary value: its bytes are what the text and XML views decode. */
const binary = computed(() => !!info.value.bytes && looksBinary(shown.value, type.value));
/** The text view: the first MiB (a binary's bytes as UTF-8). */
const viewText = computed(() => (binary.value ? bytesText(info.value.bytes!.subarray(0, TEXT_SHOWN)) : fullText.value.slice(0, TEXT_SHOWN)));
const textLonger = computed(() => (binary.value ? info.value.bytes!.length > TEXT_SHOWN : fullText.value.length > TEXT_SHOWN));
/** The JSON tree's one row (stable arrays: the tree resets when its columns change). */
const treeColumns = computed<ResultColumn[]>(() => [{ name: props.title, type_name: props.column?.type_name ?? 'json' }]);
const treeRows = computed<Cell[][]>(() => [[shown.value]]);
const xmlText = computed(() => (binary.value ? bytesText(info.value.bytes!) : typeof shown.value === 'string' ? shown.value : ''));
const facts = computed(() => {
  const b = info.value.bytes;
  if (!b || (!binary.value && info.value.kind !== 'svg')) return null;
  return { kind: info.value.kind?.toUpperCase() ?? null, size: formatBytes(b.length) };
});

// -- footer -----------------------------------------------------------------------------------
async function copy() {
  // A vector: its numbers as a JSON array (the positions are the viewer's).
  await navigator.clipboard.writeText(values.value ? JSON.stringify(values.value) : fullText.value);
  ElMessage.success({ message: t('common:copied'), duration: 1200 });
}

const savable = computed(() => canSave(info.value.bytes, cut.value));
async function saveToFile() {
  const bytes = info.value.bytes;
  if (!bytes || !savable.value) return;
  const kind = info.value.kind;
  const name = fileName(props.title, kind);
  const ext = name.slice(name.lastIndexOf('.') + 1);
  await saveBinaryFile(toBase64(bytes), name, [{ name: kind?.toUpperCase() ?? t('results:viewer.binaryFilter'), extensions: [ext] }]);
}

/** `asBytes`: the user's pick where the cell takes either (`load.as` 'either'). */
async function loadFromFile(asBytes?: boolean) {
  const mode = props.load;
  if (!mode || mode.as === null) return;
  const bytes = mode.as === 'either' ? !!asBytes : mode.as === 'bytes';
  try {
    const path = await open({ multiple: false, directory: false });
    if (typeof path !== 'string') return;
    const file = await cellsApi.readFile(path, bytes);
    emit('load', file.value, bytes);
    shown.value = file.value;
    cut.value = false;
    notice.value = null;
    ElMessage.success({ message: t('results:viewer.loaded', { size: formatBytes(file.size) }), duration: 2500 });
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
</script>

<template>
  <el-dialog :model-value="true" :title="title" width="720px" append-to-body @close="$emit('close')">
    <template v-if="isVector">
      <div v-if="values" class="cv-facts">
        <span v-if="element"><em>{{ $t('vectors:viewer.element') }}</em>{{ element }}</span>
        <span><em>{{ $t('vectors:viewer.dims') }}</em>{{ values.length }}<small v-if="declared !== null">{{ $t('vectors:viewer.declared', { dims: declared }) }}</small></span>
        <template v-if="stats">
          <span><em>{{ $t('vectors:viewer.norm') }}</em>{{ fmt(stats.norm) }}</span>
          <span><em>{{ $t('vectors:viewer.min') }}</em>{{ fmt(stats.min) }}</span>
          <span><em>{{ $t('vectors:viewer.max') }}</em>{{ fmt(stats.max) }}</span>
        </template>
        <span v-else>{{ $t('vectors:viewer.empty') }}</span>
      </div>
      <div v-else class="cv-facts">
        <span>{{ $t('vectors:viewer.sparse') }}</span>
        <span v-if="vector?.dims != null"><em>{{ $t('vectors:viewer.dims') }}</em>{{ vector.dims }}</span>
      </div>
      <pre class="cv nm-selectable" :class="{ 'cv-vec': values }">{{ fullText }}</pre>
    </template>
    <template v-else>
      <div class="cv-bar">
        <el-radio-group v-if="views.length > 1" v-model="view" size="small">
          <el-radio-button v-for="v in views" :key="v" :value="v">{{ $t(`results:viewer.views.${v}`) }}</el-radio-button>
        </el-radio-group>
        <div v-if="facts" class="cv-facts">
          <span v-if="facts.kind">{{ facts.kind }}</span>
          <span>{{ facts.size }}</span>
          <span v-if="view === 'image' && imageSize && imageSize[0] > 0">{{ $t('results:viewer.dims', { width: imageSize[0], height: imageSize[1] }) }}</span>
        </div>
      </div>
      <p v-if="reading" class="cv-note">{{ $t('results:viewer.reading') }}</p>
      <p v-if="notice" class="cv-note cv-warn">{{ notice }}</p>
      <p v-if="imageFailed" class="cv-note cv-warn">{{ $t('results:viewer.imageFailed') }}</p>
      <p v-if="info.kind === 'pdf'" class="cv-note">{{ $t('results:viewer.pdf') }}</p>

      <template v-if="view === 'text'">
        <pre class="cv nm-selectable">{{ viewText }}</pre>
        <p v-if="textLonger" class="cv-note">{{ $t('results:viewer.textShown') }}</p>
      </template>
      <div v-else-if="view === 'json'" class="cv-tree">
        <JsonTreeView :columns="treeColumns" :rows="treeRows" :open-levels="3" />
      </div>
      <CellXmlView v-else-if="view === 'xml'" :text="xmlText" />
      <CellHexView v-else-if="view === 'hex' && info.bytes" :bytes="info.bytes" />
      <CellImageView
        v-else-if="view === 'image' && info.bytes && info.kind && info.kind !== 'pdf'"
        :bytes="info.bytes"
        :kind="info.kind"
        @size="(w: number, h: number) => (imageSize = [w, h])"
        @failed="onImageFailed"
      />
    </template>
    <template #footer>
      <div class="cv-foot">
        <template v-if="!isVector">
          <span v-if="info.bytes" :title="savable ? undefined : $t('results:viewer.saveCut')">
            <el-button :disabled="!savable" @click="saveToFile">{{ $t('results:viewer.save') }}</el-button>
          </span>
          <template v-if="load?.as === 'either'">
            <el-button :disabled="reading" @click="loadFromFile(false)">{{ $t('results:viewer.loadAsText') }}</el-button>
            <el-button :disabled="reading" @click="loadFromFile(true)">{{ $t('results:viewer.loadAsBytes') }}</el-button>
          </template>
          <span v-else-if="load" :title="load.as === null ? load.reason : undefined">
            <el-button :disabled="load.as === null || reading" @click="() => loadFromFile()">{{ $t('results:viewer.load') }}</el-button>
          </span>
        </template>
        <span class="cv-gap" />
        <el-button @click="copy">{{ values ? $t('vectors:viewer.copyJson') : $t('common:copy') }}</el-button>
        <el-button type="primary" @click="$emit('close')">{{ $t('common:close') }}</el-button>
      </div>
    </template>
  </el-dialog>
</template>

<style scoped>
.cv {
  max-height: 60vh;
  overflow: auto;
  margin: 0;
  padding: 10px 12px;
  font-family: var(--nm-mono);
  font-size: 12px;
  background: var(--ide-editor);
  border: 1px solid var(--nm-border-soft);
  white-space: pre-wrap;
  word-break: break-word;
}
/* A vector's numbers stay in their columns: no wrapping, scroll sideways. */
.cv.cv-vec { white-space: pre; word-break: normal; color: var(--nm-syn-number); }
.cv-facts { display: flex; flex-wrap: wrap; gap: 6px 18px; margin: 0 0 8px; font-size: 12px; color: var(--nm-text); }
.cv-facts span { font-variant-numeric: tabular-nums; }
.cv-facts em { margin-right: 6px; font-style: normal; color: var(--nm-text-dim); }
.cv-facts small { margin-left: 6px; color: var(--nm-warning); }
.cv-bar { display: flex; align-items: center; flex-wrap: wrap; gap: 8px 18px; margin: 0 0 8px; }
.cv-bar .cv-facts { margin: 0; color: var(--nm-text-dim); }
.cv-note { margin: 0 0 8px; font-size: 12px; color: var(--nm-text-dim); }
.cv-warn { color: var(--nm-warning); }
.cv-tree { height: 60vh; display: flex; flex-direction: column; border: 1px solid var(--nm-border-soft); }
.cv-foot { display: flex; align-items: center; gap: 8px; }
.cv-foot .el-button + .el-button { margin-left: 0; }
.cv-gap { flex: 1; }
</style>
