<script setup lang="ts">
import { computed, onMounted } from 'vue';
import type { Step, StepWhen } from '../api/scheduled';
import { isLocalProvider, type AiProviderKind } from '../api/ai';
import { tb } from '../i18n/backend';
import { useAiStore } from '../stores/ai';
import { useConnectionsStore } from '../stores/connections';
import { useUiStore } from '../stores/ui';
import { isProdTag } from '../composables/prodTags';

// The "Agente IA" step of a scheduled task (docs/scheduled-tasks.md,
// `ai_agent`): an AI model works on the chosen connections (and, if given,
// only on those databases) through DBine's own tools, with the prompt and
// the task's variables, and leaves a report. It reads; data reaches a remote
// model only with "Permitir enviar datos al proveedor"; it changes data or
// structure only with "Permitir cambios", and then Settings › AI decides
// whether each change waits for the user. Edits `step.config` in place.

interface ConnScope { connection_id: string; databases: string[] }

const props = defineProps<{ step: Step }>();
const emit = defineEmits<{ change: [] }>();
const ai = useAiStore();
const conns = useConnectionsStore();
const ui = useUiStore();

const WHEN: StepWhen[] = ['always', 'alert', 'errors'];
const c = props.step.config;
if (!Array.isArray(c.connections)) c.connections = [];
if (!c.when) c.when = 'always';
for (const [k, v] of [['max_calls', 30], ['max_minutes', 15], ['approval_minutes', 10]] as const) {
  if (typeof c[k] !== 'number') c[k] = v;
}

onMounted(() => { if (!ai.detect && !ai.detecting) void ai.refresh(); });

const providers = computed(() => ai.providers.filter((p) => p.available || p.kind === c.provider));
const provider = computed(() => ai.providers.find((p) => p.kind === c.provider) ?? null);
const models = computed(() => provider.value?.models ?? []);
/** The model runs outside this computer: rows only with the opt-in. */
const remote = computed(() => !!c.provider && !isLocalProvider(c.provider as AiProviderKind));

function pickProvider(kind: AiProviderKind) {
  c.provider = kind;
  c.model = ai.providers.find((p) => p.kind === kind)?.models[0]?.id ?? '';
  if (isLocalProvider(kind)) c.allow_data = false;
  emit('change');
}

const scopes = computed(() => c.connections as ConnScope[]);
const chosen = computed({
  get: () => scopes.value.map((s) => s.connection_id),
  set: (ids: string[]) => {
    c.connections = ids.map((id) => scopes.value.find((s) => s.connection_id === id) ?? { connection_id: id, databases: [] });
    emit('change');
  },
});
const options = computed(() => [...conns.list].sort((a, b) => a.name.localeCompare(b.name)));
const nameOf = (id: string) => conns.byId(id)?.name ?? id;
/** A read-only or production connection: the AI never changes it. */
function capped(id: string): boolean {
  const x = conns.byId(id);
  return !!x && (x.config.read_only || x.tags.some(isProdTag));
}

function openAiSettings() {
  ui.openSettings('ai');
}
</script>

<template>
  <div class="sag">
    <div class="sag-row">
      <el-form-item :label="$t('scheduled:agent.provider')" class="sag-grow">
        <el-select :model-value="c.provider || null" :loading="ai.detecting" :placeholder="$t('scheduled:agent.providerPlaceholder')" @update:model-value="pickProvider">
          <el-option v-for="p in providers" :key="p.kind" :value="p.kind" :label="tb(p.label)" />
        </el-select>
      </el-form-item>
      <el-form-item :label="$t('scheduled:agent.model')" class="sag-grow">
        <el-select v-model="c.model" filterable allow-create default-first-option :reserve-keyword="false" :placeholder="$t('scheduled:agent.modelPlaceholder')" @change="emit('change')">
          <el-option v-for="m in models" :key="m.id" :value="m.id" :label="m.id" />
        </el-select>
      </el-form-item>
    </div>
    <p v-if="c.provider && provider && !provider.available" class="sag-hint sag-warn">{{ $t('scheduled:agent.providerUnavailable') }}</p>

    <el-form-item :label="$t('scheduled:agent.prompt')">
      <el-input v-model="c.prompt" type="textarea" :rows="6" :placeholder="$t('scheduled:agent.promptPlaceholder')" @input="emit('change')" />
    </el-form-item>
    <p class="sag-hint">{{ $t('scheduled:agent.promptHint') }}</p>

    <el-form-item :label="$t('scheduled:agent.connections')">
      <el-select v-model="chosen" multiple filterable class="sag-conns" :placeholder="$t('scheduled:agent.connectionsPlaceholder')">
        <el-option v-for="x in options" :key="x.id" :value="x.id" :label="x.name" />
      </el-select>
    </el-form-item>
    <div v-for="s in scopes" :key="s.connection_id" class="sag-scope">
      <span class="sag-scope-name">{{ nameOf(s.connection_id) }}</span>
      <el-select
        v-model="s.databases" multiple filterable allow-create default-first-option :reserve-keyword="false"
        class="sag-dbs" :placeholder="$t('scheduled:agent.allDatabases')" @change="emit('change')"
      />
      <span v-if="capped(s.connection_id)" class="sag-hint">{{ $t('scheduled:agent.readOnlyConnection') }}</span>
    </div>
    <p class="sag-hint">{{ $t('scheduled:agent.connectionsHint') }}</p>

    <el-checkbox v-if="remote" v-model="c.allow_data" @change="emit('change')">{{ $t('scheduled:agent.allowData') }}</el-checkbox>
    <p v-if="remote" class="sag-hint">{{ $t(c.allow_data ? 'scheduled:agent.allowDataOn' : 'scheduled:agent.allowDataOff') }}</p>
    <p v-else-if="c.provider" class="sag-hint">{{ $t('scheduled:agent.localData') }}</p>

    <el-checkbox v-model="c.allow_writes" @change="emit('change')">{{ $t('scheduled:agent.allowWrites') }}</el-checkbox>
    <div v-if="c.allow_writes" class="sag-warning">
      <el-icon><ei-warning-filled /></el-icon>
      <span>
        {{ $t('scheduled:agent.allowWritesWarning') }}
        <el-button link type="primary" size="small" @click="openAiSettings">{{ $t('scheduled:agent.openAiSettings') }}</el-button>
      </span>
    </div>

    <div class="sag-row">
      <el-form-item :label="$t('scheduled:agent.maxCalls')">
        <el-input-number v-model="c.max_calls" :min="1" :max="200" controls-position="right" @change="emit('change')" />
      </el-form-item>
      <el-form-item :label="$t('scheduled:agent.maxMinutes')">
        <el-input-number v-model="c.max_minutes" :min="1" :max="240" controls-position="right" @change="emit('change')" />
      </el-form-item>
      <el-form-item :label="$t('scheduled:agent.approvalMinutes')">
        <el-input-number v-model="c.approval_minutes" :min="1" :max="60" controls-position="right" @change="emit('change')" />
      </el-form-item>
    </div>
    <p class="sag-hint">{{ $t('scheduled:agent.limitsHint') }}</p>

    <el-form-item :label="$t('scheduled:mail.when')">
      <el-select v-model="c.when" class="sag-when" @change="emit('change')">
        <el-option v-for="w in WHEN" :key="w" :value="w" :label="$t(`scheduled:mail.whenOptions.${w}`)" />
      </el-select>
    </el-form-item>
    <p class="sag-hint">{{ $t('scheduled:agent.outputsHint') }}</p>
  </div>
</template>

<style scoped>
.sag-row { display: flex; gap: 12px; align-items: flex-end; flex-wrap: wrap; }
.sag-grow { flex: 1; min-width: 220px; }
.sag-conns { width: 100%; max-width: 520px; }
.sag-scope { display: flex; align-items: center; gap: 8px; margin: 0 0 8px; flex-wrap: wrap; }
.sag-scope-name { min-width: 140px; font-size: 12.5px; }
.sag-dbs { flex: 1; min-width: 220px; max-width: 380px; }
.sag-when { width: 320px; }
.sag-hint { margin: 0 0 10px; font-size: 11.5px; color: var(--nm-text-dim); }
.sag-warn { color: var(--nm-warning); }
.sag-warning {
  display: flex; align-items: flex-start; gap: 8px; padding: 8px 12px; margin: 4px 0 12px; border-radius: 6px;
  font-size: 12px; line-height: 1.5; background: color-mix(in srgb, var(--nm-warning) 12%, transparent); color: var(--nm-text);
}
.sag-warning .el-icon { color: var(--nm-warning); margin-top: 2px; }
</style>
