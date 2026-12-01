<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { aiApi, vendorOf, type AiProviderKind } from '../api/ai';
import type { ObjectRef, VectorQuery, VectorSearch, VectorSearchScript } from '../api/types';
import type { TableSchema } from '../api/schema-types';
import { embedText, embeddingModels, vectorSearchQuery } from '../api/vectorSearch';
import { newQuery } from '../composables/actions';
import { findTable, relationsSchema } from '../composables/fkJump';
import { vectorOfType } from '../composables/vector';
import { indexMetric, keywordFields, parseSparse, SIMILAR_K, tableHints } from '../composables/vectorSearch';
import { describe as describeFilter, type ColumnFilter } from '../composables/gridFilter';
import { rememberSearch } from '../composables/vectorSearchRuns';
import { tb } from '../i18n/backend';
import { useAiStore } from '../stores/ai';
import { useConnectionsStore } from '../stores/connections';

// "Búsqueda vectorial…" on a table (docs/vectors.md): the nearest rows to a
// vector, or to a text turned into one by an AI provider the user set up (or
// by the engine's own vectorizer), with what the engine offers (top K,
// metric, threshold, keywords for a hybrid search). The driver writes the
// native query; it opens in a new query (that runs at once with Buscar), so
// what ran is always in view. Text sent to a remote provider says so.

const props = defineProps<{
  connectionId: string;
  database: string;
  object: ObjectRef;
  /** Opened from a cell: its column and vector, and the grid's filters. */
  initial?: { column: string; vector: string; filters?: ColumnFilter[] } | null;
}>();
const emit = defineEmits<{ close: [] }>();

const { t } = useTranslation();
const conns = useConnectionsStore();
const ai = useAiStore();

const spec = computed(() => conns.driverOf(props.connectionId)?.vector_search ?? null);
const table = ref<TableSchema | undefined>();
const loading = ref(true);
const columns = computed(() =>
  (table.value?.columns ?? [])
    .map((c) => ({ name: c.name, meta: vectorOfType(c.data_type) }))
    .filter((c) => c.meta && (!c.meta.sparse || spec.value?.sparse)),
);
const column = ref(props.initial?.column ?? '');
const meta = computed(() => columns.value.find((c) => c.name === column.value)?.meta ?? null);

type Source = 'vector' | 'text' | 'server';
const source = ref<Source>('vector');
const vectorText = ref(props.initial?.vector ?? '');
const text = ref('');
const prefix = ref('');
const k = ref(SIMILAR_K);
const metric = ref<string | null>(null);
const threshold = ref<number | null>(null);
const keywords = ref('');
/** What the keywords search, where the engine names it. */
const keywordsColumn = ref('');
const keywordColumns = computed(() => keywordFields(table.value, column.value));
const fusion = ref<'rrf' | 'weighted'>('rrf');
const alpha = ref(0.5);
/** The grid's filters the panel was opened with, applied where the engine combines them. */
const gridFilters = computed(() => props.initial?.filters ?? []);
const useFilters = ref(true);

// -- the text's AI provider -------------------------------------------------
const EMBEDDERS: AiProviderKind[] = ['embedded', 'ollama', 'lm_studio', 'openai', 'azure_openai', 'gemini', 'xai', 'openai_compatible'];
const providers = computed(() => ai.providers.filter((p) => EMBEDDERS.includes(p.kind) && (p.available || p.kind === 'embedded')));
const provider = ref<AiProviderKind | null>(null);
const models = ref<{ id: string; detail: string | null }[]>([]);
const model = ref('');
const embedding = ref(false);
const providerInfo = computed(() => providers.value.find((p) => p.kind === provider.value) ?? null);
const remoteVendor = computed(() => (providerInfo.value && !providerInfo.value.local ? vendorOf(providerInfo.value.kind) ?? providerInfo.value.label : null));
// The built-in models' detail ends in "· descargado" once on disk (the
// backend's text, before it is translated for display).
const notDownloaded = computed(() => provider.value === 'embedded' && !!model.value && !(models.value.find((m) => m.id === model.value)?.detail ?? '').endsWith('· descargado'));
const download = computed(() => (model.value ? ai.downloads[model.value] ?? null : null));

watch(provider, async (p) => {
  models.value = [];
  model.value = '';
  if (!p) return;
  try {
    models.value = await embeddingModels(p);
    // The built-in default: bge-m3 reads Spanish and other languages well.
    model.value = p === 'embedded' ? 'bge-m3' : models.value[0]?.id ?? '';
  } catch (e) {
    ElMessage.warning(errorMessage(e));
  }
});

// Not the store's downloadModel: that one also makes it the chat's model.
async function downloadModel() {
  const id = model.value;
  ai.downloads[id] = { done: 0, total: 0, status: '' };
  try {
    await aiApi.downloadModel(id);
    if (provider.value) models.value = await embeddingModels(provider.value);
  } catch (e) {
    ElMessage.error(tb(errorMessage(e)));
  } finally {
    delete ai.downloads[id];
  }
}

async function makeVector() {
  if (!provider.value || !model.value || !text.value.trim()) return;
  embedding.value = true;
  try {
    const v = await embedText(provider.value, model.value, `${prefix.value}${text.value}`, meta.value?.dims ?? null);
    vectorText.value = JSON.stringify(v);
    source.value = 'vector';
  } catch (e) {
    ElMessage.error(tb(errorMessage(e)));
  } finally {
    embedding.value = false;
  }
}

// -- the request -------------------------------------------------------------
const problem = ref<string | null>(null);
function query(): VectorQuery | null {
  problem.value = null;
  if (source.value === 'server') return text.value.trim() ? { kind: 'text', text: text.value } : null;
  if (meta.value?.sparse) {
    const s = parseSparse(vectorText.value);
    if (!s) problem.value = t('vectors:search.vector.badSparse');
    return s ? { kind: 'sparse', indices: s.indices, values: s.values, dims: s.dims ?? meta.value.dims ?? null } : null;
  }
  try {
    const v = JSON.parse(vectorText.value);
    if (Array.isArray(v) && v.length && v.every((x) => typeof x === 'number' && Number.isFinite(x))) {
      if (meta.value?.dims && v.length !== meta.value.dims) {
        problem.value = t('vectors:search.vector.dims', { got: v.length, want: meta.value.dims });
        return null;
      }
      return { kind: 'dense', values: v };
    }
  } catch { /* below */ }
  problem.value = t('vectors:search.vector.bad');
  return null;
}
function request(): VectorSearch | null {
  const q = query();
  if (!q || !column.value) return null;
  return {
    column: column.value, query: q, k: k.value,
    metric: spec.value?.metrics.length ? metric.value : null,
    threshold: spec.value?.threshold ? threshold.value : null,
    keywords: spec.value?.fusions.length && keywords.value.trim() ? keywords.value : null,
    fusion: spec.value?.fusions.length && keywords.value.trim() ? fusion.value : null,
    alpha: fusion.value === 'weighted' && keywords.value.trim() ? alpha.value : null,
    filters: spec.value?.filters && useFilters.value ? gridFilters.value : [],
    column_type: meta.value,
    ...tableHints(table.value, column.value),
    keywords_column: spec.value?.keyword_field && keywords.value.trim() && keywordsColumn.value ? keywordsColumn.value : null,
    server_version: conns.live[props.connectionId]?.serverVersion || null,
  };
}

const script = ref<VectorSearchScript | null>(null);
const scriptError = ref<string | null>(null);
async function writeScript(): Promise<{ script: VectorSearchScript; req: VectorSearch } | null> {
  scriptError.value = null;
  const req = request();
  if (!req) return null;
  try {
    script.value = await vectorSearchQuery(props.connectionId, props.object, req);
    return { script: script.value, req };
  } catch (e) {
    scriptError.value = tb(errorMessage(e));
    return null;
  }
}

const running = ref(false);
async function open(run: boolean) {
  running.value = true;
  try {
    const got = await writeScript();
    if (!got) return;
    const label = source.value === 'vector'
      ? t('vectors:search.label.vector')
      : t('vectors:search.label.text', { text: text.value.trim().slice(0, 40) });
    rememberSearch(got.script, {
      connectionId: props.connectionId, database: props.database, table: props.object, column: column.value, k: got.req.k,
      vector: got.req.query.kind === 'dense' ? got.req.query.values : null, label,
      hybrid: !!got.req.keywords,
    });
    await newQuery(props.connectionId, props.database, got.script.text, t('results:similar.queryName', { table: props.object.name }), run);
    emit('close');
  } finally {
    running.value = false;
  }
}

onMounted(async () => {
  void ai.init();
  try {
    table.value = findTable(await relationsSchema(props.connectionId, props.database), props.object);
  } catch (e) {
    scriptError.value = errorMessage(e);
  } finally {
    loading.value = false;
  }
  if (!column.value) column.value = columns.value[0]?.name ?? '';
});
watch(column, (c) => {
  metric.value = spec.value ? indexMetric(table.value, c, spec.value) ?? spec.value.metrics[0] ?? null : null;
}, { immediate: true });
watch(providers, (list) => {
  if (!provider.value && list.length) provider.value = list.find((p) => p.local && p.available)?.kind ?? list[0].kind;
}, { immediate: true });
</script>

<template>
  <el-dialog :model-value="true" width="640px" append-to-body :title="$t('vectors:search.title', { table: object.name })" @close="emit('close')">
    <div v-loading="loading" class="vsd">
      <p v-if="!loading && !columns.length" class="vsd-note">{{ $t('vectors:search.noColumn') }}</p>
      <template v-else>
        <el-form label-position="top" size="small">
          <el-form-item :label="$t('vectors:search.column')">
            <el-select v-model="column">
              <el-option v-for="c in columns" :key="c.name" :value="c.name" :label="c.meta?.dims ? `${c.name} · ${c.meta.dims}` : c.name" />
            </el-select>
          </el-form-item>

          <el-radio-group v-model="source" class="vsd-source">
            <el-radio-button value="vector">{{ $t('vectors:search.source.vector') }}</el-radio-button>
            <el-radio-button value="text" :disabled="!!meta?.sparse">{{ $t('vectors:search.source.text') }}</el-radio-button>
            <el-radio-button v-if="spec?.server_text" value="server">{{ $t('vectors:search.source.server') }}</el-radio-button>
          </el-radio-group>

          <el-form-item v-if="source === 'vector'" :label="$t(meta?.sparse ? 'vectors:search.vector.sparseLabel' : 'vectors:search.vector.label')">
            <el-input v-model="vectorText" type="textarea" :rows="3" class="vsd-mono" :placeholder="meta?.sparse ? '{1:0.5,4:2}/5' : '[0.12, -0.03, 0.88, …]'" />
          </el-form-item>

          <template v-else>
            <el-form-item :label="$t('vectors:search.text.label')">
              <el-input v-model="text" type="textarea" :rows="2" />
            </el-form-item>
            <template v-if="source === 'text'">
              <div class="vsd-row">
                <el-form-item :label="$t('vectors:search.text.provider')">
                  <el-select v-model="provider">
                    <el-option v-for="p in providers" :key="p.kind" :value="p.kind" :label="p.label" />
                  </el-select>
                </el-form-item>
                <el-form-item :label="$t('vectors:search.text.model')">
                  <el-select v-model="model" filterable allow-create default-first-option>
                    <el-option v-for="m in models" :key="m.id" :value="m.id" :label="m.detail ? `${m.id} · ${tb(m.detail)}` : m.id" />
                  </el-select>
                </el-form-item>
                <el-form-item :label="$t('vectors:search.text.prefix')">
                  <el-input v-model="prefix" placeholder="search_query: " />
                </el-form-item>
              </div>
              <p class="vsd-note">{{ $t('vectors:search.text.sameModel') }}</p>
              <p v-if="remoteVendor" class="vsd-note">{{ $t('vectors:search.text.remote', { vendor: remoteVendor }) }}</p>
              <div class="vsd-actions">
                <el-button v-if="notDownloaded" size="small" :loading="!!download" @click="downloadModel">
                  {{ download ? $t('vectors:search.text.downloading', { pct: Math.floor((download.done / Math.max(download.total, 1)) * 100) }) : $t('vectors:search.text.download') }}
                </el-button>
                <el-button v-else size="small" :loading="embedding" :disabled="!text.trim() || !model" @click="makeVector">{{ $t('vectors:search.text.make') }}</el-button>
              </div>
            </template>
          </template>

          <div class="vsd-row">
            <el-form-item :label="$t('vectors:search.k')">
              <el-input-number v-model="k" :min="1" :max="spec?.max_k || 10000" controls-position="right" />
            </el-form-item>
            <el-form-item v-if="spec?.metrics.length" :label="$t('vectors:search.metric')">
              <el-select v-model="metric">
                <el-option v-for="m in spec.metrics" :key="m" :value="m" :label="$t(`vectors:metric.${m}`, m)" />
              </el-select>
            </el-form-item>
            <el-form-item v-if="spec?.threshold" :label="$t('vectors:search.threshold')">
              <el-input-number v-model="threshold" :step="0.01" controls-position="right" :placeholder="$t('vectors:search.none')" />
            </el-form-item>
          </div>

          <el-form-item v-if="gridFilters.length">
            <el-checkbox v-if="spec?.filters" v-model="useFilters">{{ $t('vectors:search.gridFilters', { n: gridFilters.length, filters: gridFilters.map(describeFilter).join(' · ') }) }}</el-checkbox>
            <span v-else class="vsd-note">{{ $t('results:similar.noFilters') }}</span>
          </el-form-item>

          <template v-if="spec?.fusions.length">
            <el-form-item :label="$t('vectors:search.keywords')">
              <el-input v-model="keywords" :placeholder="$t('vectors:search.keywordsHint')" />
            </el-form-item>
            <div v-if="keywords.trim()" class="vsd-row">
              <el-form-item v-if="spec.keyword_field" :label="$t('vectors:search.keywordsColumn')">
                <el-select v-model="keywordsColumn" clearable :placeholder="$t('vectors:search.keywordsColumnDefault')">
                  <el-option v-for="c in keywordColumns" :key="c" :value="c" :label="c" />
                </el-select>
              </el-form-item>
              <el-form-item :label="$t('vectors:search.fusion')">
                <el-select v-model="fusion">
                  <el-option v-for="f in spec.fusions" :key="f" :value="f" :label="$t(`vectors:search.fusions.${f}`)" />
                </el-select>
              </el-form-item>
              <el-form-item v-if="fusion === 'weighted'" :label="$t('vectors:search.alpha')">
                <el-slider v-model="alpha" :min="0" :max="1" :step="0.05" />
              </el-form-item>
            </div>
          </template>
        </el-form>

        <div v-if="problem" class="vsd-error">{{ problem }}</div>
        <div v-if="scriptError" class="vsd-error">{{ scriptError }}</div>
        <pre v-if="script && !scriptError" class="vsd-script nm-selectable">{{ script.text }}</pre>
      </template>
    </div>
    <template #footer>
      <div class="vsd-foot">
        <el-button :disabled="!columns.length" @click="writeScript">{{ $t('vectors:search.preview') }}</el-button>
        <el-button :disabled="!columns.length || running" @click="open(false)">{{ $t('vectors:search.openInQuery') }}</el-button>
        <span style="flex: 1" />
        <el-button @click="emit('close')">{{ $t('common:cancel') }}</el-button>
        <el-button type="primary" :loading="running" :disabled="!columns.length" @click="open(true)">{{ $t('vectors:search.run') }}</el-button>
      </div>
    </template>
  </el-dialog>
</template>

<style scoped lang="scss">
.vsd { min-height: 80px; }
.vsd-note { margin: 0 0 6px; color: var(--nm-text-dim); font-size: 12px; }
.vsd-source { margin-bottom: 10px; }
.vsd-row { display: flex; gap: 12px; flex-wrap: wrap; }
.vsd-row .el-form-item { flex: 1; min-width: 140px; }
.vsd-actions { margin-bottom: 8px; }
.vsd-mono :deep(textarea) { font-family: var(--nm-mono); font-size: 12px; }
.vsd-script {
  margin: 8px 0 0; padding: 8px 10px; max-height: 24vh; overflow: auto; border: 1px solid var(--nm-border); border-radius: 4px;
  background: var(--ide-editor, var(--nm-bg-elev)); font-family: var(--nm-mono); font-size: 12px; white-space: pre-wrap;
}
.vsd-error {
  margin-top: 8px; padding: 6px 10px; border-radius: 3px; border: 1px solid color-mix(in srgb, var(--nm-danger) 50%, transparent);
  background: color-mix(in srgb, var(--nm-danger) 10%, transparent); color: var(--nm-text); font-size: 12px; white-space: pre-wrap;
}
.vsd-foot { display: flex; align-items: center; gap: 8px; }
.vsd-foot .el-button { margin: 0; }
</style>
