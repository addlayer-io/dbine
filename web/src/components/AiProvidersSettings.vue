<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { ElMessage } from 'element-plus';
import { errorMessage } from '../api/client';
import { aiApi, isApiProvider, type AiProvider } from '../api/ai';
import { downloadAiModel, downloadPercent, modelSize } from '../composables/aiModels';
import { tb } from '../i18n/backend';
import { useAiStore } from '../stores/ai';
import AiApiKeyDialog from './AiApiKeyDialog.vue';
import AiModelSelect from './AiModelSelect.vue';

// Settings › AI assistant: the models and providers (docs/ai-assistant.md,
// "Providers"): the built-in models, what's installed on this machine, and
// the user's own API keys. The only place they're set up; the chat only
// switches among the ones that are ready.

const ai = useAiStore();
const busy = ref(false);
/** The API-key provider whose form is open. */
const keyFor = ref<AiProvider | null>(null);

onMounted(() => ai.init());

const onMachine = computed(() => ai.providers.filter((p) => p.kind !== 'embedded' && !isApiProvider(p.kind)));
const withKey = computed(() => ai.providers.filter((p) => isApiProvider(p.kind)));
const ollamaModel = computed(() => ai.detect?.ollama_recommended_model ?? 'qwen2.5-coder:7b');
const ollamaPull = computed(() => ai.downloads[`ollama:${ollamaModel.value}`]);
const inUse = (kind: string, model?: string) => ai.provider?.kind === kind && (!model || ai.model === model);

async function startOllama() {
  busy.value = true;
  try { await aiApi.startOllama(); await ai.refresh(); } catch (e) { ElMessage.error(errorMessage(e)); } finally { busy.value = false; }
}
async function pullOllama() {
  try { await ai.pullOllama(ollamaModel.value); } catch (e) { ElMessage.error(errorMessage(e)); }
}
</script>

<template>
  <div class="aps">
    <div v-if="!ai.detect" class="aps-muted"><el-icon class="is-loading"><ei-loading /></el-icon> {{ $t('ai:setup.detecting') }}</div>
    <template v-else>
      <div class="aps-head">
        <h4>{{ $t('ai:head.setup') }}</h4>
        <el-button size="small" :loading="ai.detecting" @click="ai.refresh()"><el-icon v-if="!ai.detecting"><ei-refresh /></el-icon>&nbsp;{{ $t('ai:setup.redetect') }}</el-button>
      </div>
      <AiModelSelect class="aps-model" data-test="ai-model-in-use" />
      <p v-if="!ai.provider" class="aps-muted">
        <i18next :translation="$t('ai:setup.lead')">
          <template #model><b>{{ $t('ai:setup.leadModel') }}</b></template>
        </i18next>
      </p>

      <h5>{{ $t('ai:api.heading') }}</h5>
      <p class="aps-muted">{{ $t('ai:api.lead') }}</p>
      <div v-for="p in withKey" :key="p.kind" class="aps-row" :data-test="`ai-api-${p.kind}`">
        <span class="aps-dot" :class="{ ok: p.available, warn: (p.key_saved || !!p.base_url) && !p.available }" />
        <div>
          <strong>{{ tb(p.label) }}</strong>
          <span class="aps-muted">{{ tb(p.status) }}</span>
        </div>
        <el-button size="small" @click="keyFor = p">{{ $t(p.key_saved || p.base_url ? 'ai:api.edit' : 'ai:api.configure') }}</el-button>
        <el-button v-if="p.available" size="small" :disabled="inUse(p.kind)" @click="ai.choose(p.kind)">{{ $t('ai:setup.use') }}</el-button>
      </div>

      <h5>{{ $t('ai:setup.detected') }}</h5>
      <div v-for="p in onMachine" :key="p.kind" class="aps-row" :data-test="`ai-local-${p.kind}`">
        <span class="aps-dot" :class="{ ok: p.available, warn: p.installed && !p.available }" />
        <div>
          <strong>{{ tb(p.label) }}</strong>
          <span class="aps-muted">{{ tb(p.status) }}</span>
        </div>
        <el-button v-if="p.action === 'start_ollama'" size="small" :loading="busy" @click="startOllama">{{ $t('common:open') }}</el-button>
        <span v-else-if="p.action === 'pull_model' && ollamaPull" class="aps-muted">{{ tb(ollamaPull.status) }}</span>
        <el-button v-else-if="p.action === 'pull_model'" size="small" @click="pullOllama">{{ $t('ai:setup.pull', { model: ollamaModel }) }}</el-button>
        <el-button v-else-if="p.available" size="small" :disabled="inUse(p.kind)" @click="ai.choose(p.kind)">{{ $t('ai:setup.use') }}</el-button>
      </div>
      <p class="aps-muted">{{ $t('ai:setup.cliNote') }}</p>

      <h5>{{ $t('ai:setup.embedded') }}</h5>
      <p v-if="!ai.detect.embedded_enabled" class="aps-muted">{{ $t('ai:setup.embeddedUnavailable') }}</p>
      <div v-for="m in ai.detect.catalog" v-else :key="m.id" class="aps-row">
        <div>
          <strong>{{ tb(m.label) }}</strong>
          <span v-if="m.recommended" class="aps-tag">{{ $t('ai:setup.recommended') }}</span>
          <span class="aps-muted">{{ tb(m.detail) }}</span>
          <el-progress v-if="ai.downloads[m.id]" :percentage="downloadPercent(m.id)" :stroke-width="4" style="margin-top: 4px" />
        </div>
        <el-button v-if="m.installed" size="small" :disabled="inUse('embedded', m.id)" @click="ai.choose('embedded', m.id)">{{ $t('ai:setup.use') }}</el-button>
        <el-button v-else-if="ai.downloads[m.id]" size="small" :title="$t('ai:setup.pauseHint')" @click="ai.cancelDownload(m.id)">{{ $t('ai:setup.pause') }}</el-button>
        <el-button v-else size="small" type="primary" plain @click="downloadAiModel(m.id)">{{ $t('ai:setup.download', { size: modelSize(m.size) }) }}</el-button>
      </div>
    </template>
    <AiApiKeyDialog :provider="keyFor" @close="keyFor = null" @changed="ai.refresh()" />
  </div>
</template>

<style scoped>
.aps { margin: 4px 0 16px; padding-bottom: 12px; border-bottom: 1px solid var(--nm-border-soft); }
.aps-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 8px; }
.aps h4 { margin: 0; font-size: 13px; color: var(--nm-text-strong); }
.aps h5 { margin: 16px 0 4px; font-size: 12px; color: var(--nm-text-strong); }
.aps p { margin: 4px 0; line-height: 1.5; }
.aps-model { max-width: 320px; }
.aps-muted { color: var(--nm-text-dim); font-size: 12px; }
.aps-row { display: flex; align-items: center; gap: 8px; padding: 6px 0; border-bottom: 1px solid var(--nm-border-soft, var(--nm-border)); }
.aps-row > div { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 1px; }
.aps-row .el-button { margin: 0; }
.aps-tag { align-self: flex-start; font-size: 10.5px; padding: 0 6px; border-radius: 8px; background: color-mix(in srgb, var(--nm-success) 18%, transparent); color: var(--nm-success); }
.aps-dot { width: 8px; height: 8px; border-radius: 50%; background: var(--nm-text-muted); flex: none; }
.aps-dot.ok { background: var(--nm-success); }
.aps-dot.warn { background: var(--nm-warning); }
</style>
