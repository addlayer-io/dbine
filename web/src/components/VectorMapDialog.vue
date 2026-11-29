<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref, shallowRef, watch } from 'vue';
import { useTranslation } from 'i18next-vue';
import { api, errorKind, errorMessage } from '../api/client';
import type { ObjectRef } from '../api/types';
import type { TableSchema } from '../api/schema-types';
import { vectorMap, type MapClustering, type MapProjection, type VectorMapResult } from '../api/vectorSearch';
import { resolvedTheme } from '../composables/appearance';
import { INKS } from '../composables/chartOption';
import { echarts } from '../composables/chartRender';
import { findTable, relationsSchema } from '../composables/fkJump';
import { vectorOfType } from '../composables/vector';
import { DEFAULT_VIEW, mapOption, type MapData, type View3D } from '../composables/vectorMapOption';
import { tb } from '../i18n/backend';
import { useConnectionsStore } from '../stores/connections';
import { CJK_FONTS } from '../styles/fonts';

// "Mapa de embeddings…" on a table (docs/vectors.md): the first rows'
// vectors projected to 2D or 3D (PCA, t-SNE or UMAP), coloured by a column
// or by clusters found on the original vectors, each point named by a column.
// Picking a point shows its nearest neighbours in the sample. It always
// says it is the first N rows, never the whole table. 3D is turned by
// dragging and zoomed with the wheel (drawn by vectorMapOption, no WebGL).

const props = defineProps<{ connectionId: string; database: string; object: ObjectRef }>();
/** "Color por" the clusters (not a column name: no column starts with U+0001). */
const CLUSTER = '\u0001cluster';
const emit = defineEmits<{ close: [] }>();
const { t } = useTranslation();
const conns = useConnectionsStore();

const table = ref<TableSchema | undefined>();
const columns = computed(() => table.value?.columns ?? []);
const vectorColumns = computed(() => columns.value.filter((c) => vectorOfType(c.data_type) && !vectorOfType(c.data_type)?.sparse));
const otherColumns = computed(() => columns.value.filter((c) => !vectorOfType(c.data_type)));
const column = ref('');
const sample = ref(2000);
const projection = ref<MapProjection>('pca');
const dims = ref<2 | 3>(2);
const clusterMethod = ref<'none' | 'k_means' | 'dbscan'>('none');
const k = ref(5);
const eps = ref(0.3);
const minPoints = ref(5);
const colorBy = ref<string>('');
const labelBy = ref<string>('');
const normalize = ref(true);

const busy = ref(false);
const error = ref<string | null>(null);
const result = shallowRef<VectorMapResult | null>(null);
const picked = ref<number | null>(null);
/** The drawn map is 3D (its points have a third coordinate). */
const is3D = computed(() => !!result.value?.points.some((p) => p[2] !== 0));
let mapId = '';

const host = ref<HTMLDivElement | null>(null);
const chart = shallowRef<ReturnType<typeof echarts.init> | null>(null);
let ro: ResizeObserver | null = null;
/** The 3D view: dragging turns it, the wheel zooms it. */
const view = ref<View3D>({ ...DEFAULT_VIEW });
let drag: { x: number; y: number; yaw: number; pitch: number } | null = null;
/** A slow turn while nobody touches the 3D map; any drag or zoom stops it. */
const spinning = ref(false);
let spinFrame = 0;
let lastSpin = 0;
function spin(t: number) {
  if (!spinning.value) return;
  if (t - lastSpin > 33) {
    view.value = { ...view.value, yaw: view.value.yaw + 0.008 };
    lastSpin = t;
  }
  spinFrame = requestAnimationFrame(spin);
}
watch(spinning, (on) => {
  cancelAnimationFrame(spinFrame);
  if (on) spinFrame = requestAnimationFrame(spin);
});
function onPointerDown(e: PointerEvent) {
  if (!is3D.value) return;
  spinning.value = false;
  drag = { x: e.clientX, y: e.clientY, yaw: view.value.yaw, pitch: view.value.pitch };
  (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
}
function onPointerMove(e: PointerEvent) {
  if (!drag) return;
  const pitch = Math.max(-1.5, Math.min(1.5, drag.pitch + (e.clientY - drag.y) * 0.01));
  view.value = { ...view.value, yaw: drag.yaw + (e.clientX - drag.x) * 0.01, pitch };
}
function onPointerUp() {
  drag = null;
}
function onWheel(e: WheelEvent) {
  if (!is3D.value) return;
  e.preventDefault();
  spinning.value = false;
  const zoom = Math.max(0.5, Math.min(4, view.value.zoom * (e.deltaY < 0 ? 1.1 : 1 / 1.1)));
  view.value = { ...view.value, zoom };
}

const clustering = computed<MapClustering | null>(() =>
  clusterMethod.value === 'k_means' ? { method: 'k_means', k: k.value }
    : clusterMethod.value === 'dbscan' ? { method: 'dbscan', eps: eps.value, min_points: minPoints.value }
      : null);

async function draw() {
  if (!column.value) return;
  busy.value = true;
  error.value = null;
  picked.value = null;
  mapId = crypto.randomUUID();
  try {
    view.value = { ...DEFAULT_VIEW };
    spinning.value = false;
    result.value = await vectorMap({
      connectionId: props.connectionId, database: props.database, object: props.object, column: column.value, sample: sample.value,
      request: { projection: projection.value, dims: dims.value, clustering: clustering.value, neighbors: 10, normalize: normalize.value },
      labelColumn: labelBy.value || null,
      colorColumn: colorBy.value && colorBy.value !== CLUSTER ? colorBy.value : null,
      mapId,
    });
    if (clusterMethod.value !== 'none' && !colorBy.value) colorBy.value = CLUSTER;
    spinning.value = dims.value === 3;
  } catch (e) {
    if (errorKind(e) !== 'cancelled') error.value = tb(errorMessage(e));
  } finally {
    busy.value = false;
  }
}
function cancel() {
  if (busy.value && mapId) void api.cancelQuery(`vmap:${mapId}`).catch(() => {});
}

const data = computed<MapData | null>(() => {
  const r = result.value;
  if (!r) return null;
  const groups = colorBy.value === CLUSTER
    ? (r.clusters ? r.clusters.map(String) : null)
    : colorBy.value && r.colors.length ? r.colors.map((v) => (v === null || v === undefined ? 'NULL' : String(v))) : null;
  return { points: r.points, labels: r.labels, groups, neighbors: r.neighbors };
});
const texts = computed(() => ({
  group: (key: string) => (colorBy.value === CLUSTER ? t('vectors:map.cluster', { n: Number(key) + 1 }) : key),
  others: t('vectors:map.others'), noise: t('vectors:map.noise'), all: t('vectors:map.all'),
  picked: t('vectors:map.picked'), neighbors: t('vectors:map.neighbors'),
}));
const option = computed(() => {
  if (!data.value || !result.value) return null;
  const ink = INKS[resolvedTheme.value];
  const font = `-apple-system, BlinkMacSystemFont, 'Segoe UI', sans-serif, ${CJK_FONTS}`;
  return mapOption(data.value, is3D.value ? 3 : 2, picked.value, ink, texts.value, font, view.value);
});

watch(option, async (o) => {
  if (!o) return;
  await nextTick();
  if (!host.value) return;
  if (!chart.value) {
    chart.value = echarts.init(host.value, undefined, { renderer: 'canvas' });
    chart.value.on('click', (p) => {
      const idx = (p.data as { idx?: number } | null)?.idx;
      if (typeof idx === 'number') picked.value = picked.value === idx ? null : idx;
    });
    ro = new ResizeObserver(() => chart.value?.resize());
    ro.observe(host.value);
  }
  chart.value.setOption(o, { notMerge: true, lazyUpdate: true });
});

const pickedNear = computed(() => {
  const r = result.value;
  const p = picked.value;
  return r && p !== null ? (r.neighbors[p] ?? []).map((j) => r.labels[j]) : [];
});

onMounted(async () => {
  try {
    table.value = findTable(await relationsSchema(props.connectionId, props.database), props.object);
  } catch (e) {
    error.value = errorMessage(e);
  }
  column.value = vectorColumns.value[0]?.name ?? '';
  // The table's key names its rows, when it has one.
  labelBy.value = table.value?.primary_key?.columns[0] ?? otherColumns.value[0]?.name ?? '';
  const spec = conns.driverOf(props.connectionId)?.vector_search;
  // An index for inner product or L2 keeps lengths; cosine (the usual) normalizes.
  const metric = (table.value?.indexes ?? []).find((ix) => ix.vector && ix.columns.includes(column.value))?.vector?.metric;
  normalize.value = !metric || metric === 'cosine' || !spec;
});
onBeforeUnmount(() => {
  cancel();
  spinning.value = false;
  cancelAnimationFrame(spinFrame);
  ro?.disconnect();
  chart.value?.dispose();
});
</script>

<template>
  <el-dialog :model-value="true" width="min(1100px, 94vw)" top="4vh" append-to-body :title="$t('vectors:map.title', { table: object.name })" @close="emit('close')">
    <p v-if="table && !vectorColumns.length" class="vm-note">{{ $t('vectors:map.noColumn') }}</p>
    <template v-else>
      <el-form inline size="small" class="vm-form" @submit.prevent>
        <el-form-item :label="$t('vectors:search.column')">
          <el-select v-model="column" style="width: 160px">
            <el-option v-for="c in vectorColumns" :key="c.name" :value="c.name" :label="c.name" />
          </el-select>
        </el-form-item>
        <el-form-item :label="$t('vectors:map.sample')">
          <el-select v-model="sample" style="width: 100px">
            <el-option v-for="n in [500, 1000, 2000, 5000]" :key="n" :value="n" :label="n.toLocaleString()" />
          </el-select>
        </el-form-item>
        <el-form-item :label="$t('vectors:map.projection')">
          <el-radio-group v-model="projection">
            <el-radio-button value="pca">PCA</el-radio-button>
            <el-radio-button value="tsne">t-SNE</el-radio-button>
            <el-radio-button value="umap">UMAP</el-radio-button>
          </el-radio-group>
        </el-form-item>
        <el-form-item :label="$t('vectors:map.view')">
          <el-radio-group v-model="dims">
            <el-radio-button :value="2">2D</el-radio-button>
            <el-radio-button :value="3">3D</el-radio-button>
          </el-radio-group>
        </el-form-item>
        <el-form-item :label="$t('vectors:map.clusters')">
          <el-select v-model="clusterMethod" style="width: 120px">
            <el-option value="none" :label="$t('vectors:search.none')" />
            <el-option value="k_means" label="k-means" />
            <el-option value="dbscan" label="DBSCAN" />
          </el-select>
        </el-form-item>
        <el-form-item v-if="clusterMethod === 'k_means'" label="k">
          <el-input-number v-model="k" :min="2" :max="20" controls-position="right" style="width: 90px" />
        </el-form-item>
        <template v-if="clusterMethod === 'dbscan'">
          <el-form-item label="eps" :title="$t('vectors:map.epsHint')">
            <el-input-number v-model="eps" :min="0.01" :max="2" :step="0.05" controls-position="right" style="width: 100px" />
          </el-form-item>
          <el-form-item :label="$t('vectors:map.minPoints')">
            <el-input-number v-model="minPoints" :min="2" :max="50" controls-position="right" style="width: 90px" />
          </el-form-item>
        </template>
        <el-form-item :label="$t('vectors:map.colorBy')">
          <el-select v-model="colorBy" clearable style="width: 150px" :placeholder="$t('vectors:search.none')">
            <el-option v-if="clusterMethod !== 'none'" :value="CLUSTER" :label="$t('vectors:map.byCluster')" />
            <el-option v-for="c in otherColumns" :key="c.name" :value="c.name" :label="c.name" />
          </el-select>
        </el-form-item>
        <el-form-item :label="$t('vectors:map.labelBy')">
          <el-select v-model="labelBy" style="width: 150px">
            <el-option v-for="c in otherColumns" :key="c.name" :value="c.name" :label="c.name" />
          </el-select>
        </el-form-item>
        <el-form-item>
          <el-button v-if="busy" @click="cancel">{{ $t('common:cancel') }}</el-button>
          <el-button type="primary" :loading="busy" :disabled="!column" @click="draw">{{ $t('vectors:map.draw') }}</el-button>
        </el-form-item>
      </el-form>
      <div v-if="error" class="vm-error">{{ error }}</div>
      <p v-if="result" class="vm-note">
        {{ $t('vectors:map.sampleNote', { n: result.read.toLocaleString(), shown: result.points.length.toLocaleString() }) }}
        <template v-if="result.skipped">· {{ $t('vectors:map.skipped', { n: result.skipped }) }}</template>
        · {{ $t('vectors:map.pickHint') }}
        <template v-if="is3D">
          · {{ $t('vectors:map.rotateHint') }}
          <el-button size="small" text @click="spinning = !spinning">{{ $t(spinning ? 'vectors:map.stopSpin' : 'vectors:map.spin') }}</el-button>
        </template>
      </p>
      <div
        v-show="result" ref="host" :class="['vm-chart', { 'vm-3d': is3D }]"
        @pointerdown="onPointerDown" @pointermove="onPointerMove" @pointerup="onPointerUp" @pointercancel="onPointerUp" @wheel="onWheel"
      />
      <p v-if="picked !== null && result" class="vm-note vm-near nm-selectable">
        <strong>{{ result.labels[picked] }}</strong> — {{ $t('vectors:map.nearest') }}: {{ pickedNear.join(' · ') }}
      </p>
    </template>
  </el-dialog>
</template>

<style scoped lang="scss">
.vm-form { display: flex; flex-wrap: wrap; gap: 0 4px; }
.vm-form .el-form-item { margin-bottom: 8px; margin-right: 10px; }
.vm-note { margin: 0 0 6px; color: var(--nm-text-dim); font-size: 12px; }
.vm-near { margin-top: 6px; color: var(--nm-text); }
.vm-chart { width: 100%; height: min(62vh, 640px); border: 1px solid var(--nm-border); border-radius: 4px; }
.vm-3d { cursor: grab; touch-action: none; }
.vm-3d:active { cursor: grabbing; }
.vm-error {
  margin-bottom: 8px; padding: 6px 10px; border-radius: 3px; border: 1px solid color-mix(in srgb, var(--nm-danger) 50%, transparent);
  background: color-mix(in srgb, var(--nm-danger) 10%, transparent); color: var(--nm-text); font-size: 12px; white-space: pre-wrap;
}
</style>
