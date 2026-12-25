<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { errorMessage } from '../api/client';
import { forwardsApi, type NetworkTools } from '../api/forwards';
import type { K8sValues } from '../composables/networkForward';

// Kubernetes port-forward (docs/networking.md): DBine runs `kubectl
// port-forward` to a pod, service or deployment with the user's kubeconfig
// and points the driver at the local port. Settings are the connection's
// `k8s.*` options; no secrets. The lists come from kubectl when it can list
// them; any name can be typed too.

const model = defineModel<K8sValues>({ required: true });
const props = defineProps<{
  /** The connection's port: the remote port when none is set. */
  port: string;
  tools: NetworkTools | null;
}>();

const contexts = ref<string[]>([]);
const current = ref<string | null>(null);
const namespaces = ref<string[]>([]);
const targets = ref<string[]>([]);
const listError = ref('');
let asked = 0;

async function loadContexts() {
  if (!props.tools?.kubectl) return;
  try {
    const r = await forwardsApi.kubeContexts();
    contexts.value = r.contexts;
    current.value = r.current;
  } catch (e) {
    listError.value = errorMessage(e);
  }
}

watch(() => model.value.enabled && !!props.tools?.kubectl, (on) => { if (on) void loadContexts(); }, { immediate: true });

// The context's namespaces and the namespace's targets: listed when they
// change (a cluster may refuse; the fields still take any name).
watch(
  () => [model.value.enabled && !!props.tools?.kubectl, model.value.context, model.value.namespace, model.value.kind] as const,
  async ([on, context, namespace, kind], before) => {
    if (!on) return;
    const mine = ++asked;
    listError.value = '';
    try {
      if (!before || before[1] !== context || !before[0]) {
        const ns = await forwardsApi.kubeNamespaces(context);
        if (mine === asked) namespaces.value = ns;
      }
      const t = await forwardsApi.kubeTargets(context, namespace, kind);
      if (mine === asked) targets.value = t;
    } catch (e) {
      if (mine === asked) {
        targets.value = [];
        listError.value = errorMessage(e);
      }
    }
  },
  { immediate: true },
);

const missingKubectl = computed(() => !!props.tools && !props.tools.sandboxed && !props.tools.kubectl);
</script>

<template>
  <section class="fw" :class="{ on: model.enabled }" data-k8s-section>
    <header class="fw-head">
      <el-switch v-model="model.enabled" size="small" data-k8s-switch />
      <div>
        <strong>{{ $t('tunnel:k8s.title') }}</strong>
        <span>{{ $t('tunnel:k8s.subtitle') }}</span>
      </div>
    </header>
    <div v-if="model.enabled" class="fw-body">
      <div v-if="tools?.sandboxed" class="fw-help fw-missing">{{ $t('tunnel:sandboxed') }}</div>
      <div v-if="missingKubectl" class="fw-help fw-missing" data-k8s-missing>{{ $t('tunnel:k8s.missingKubectl') }}</div>
      <div class="fw-row">
        <el-form-item :label="$t('tunnel:k8s.context')" class="fw-grow">
          <el-select
            v-model="model.context" class="fw-grow" filterable allow-create default-first-option clearable
            :placeholder="current ? $t('tunnel:k8s.contextCurrent', { name: current }) : $t('tunnel:k8s.contextDefault')"
            data-k8s-context
          >
            <el-option v-for="c in contexts" :key="c" :value="c" :label="c" />
          </el-select>
        </el-form-item>
        <el-form-item :label="$t('tunnel:k8s.namespace')" class="fw-grow">
          <el-select
            v-model="model.namespace" class="fw-grow" filterable allow-create default-first-option clearable
            :placeholder="$t('tunnel:k8s.namespaceDefault')"
            data-k8s-namespace
          >
            <el-option v-for="n in namespaces" :key="n" :value="n" :label="n" />
          </el-select>
        </el-form-item>
      </div>
      <el-form-item :label="$t('tunnel:k8s.kind')">
        <el-radio-group v-model="model.kind" size="small">
          <el-radio-button value="service">{{ $t('tunnel:k8s.service') }}</el-radio-button>
          <el-radio-button value="pod">{{ $t('tunnel:k8s.pod') }}</el-radio-button>
          <el-radio-button value="deployment">{{ $t('tunnel:k8s.deployment') }}</el-radio-button>
        </el-radio-group>
      </el-form-item>
      <div class="fw-row">
        <el-form-item :label="$t('tunnel:k8s.name')" required class="fw-grow">
          <el-select
            v-model="model.name" class="fw-grow" filterable allow-create default-first-option
            :placeholder="$t('tunnel:k8s.namePlaceholder')" :no-data-text="$t('tunnel:k8s.noTargets')"
            data-k8s-name
          >
            <el-option v-for="t in targets" :key="t" :value="t" :label="t" />
          </el-select>
        </el-form-item>
        <el-form-item :label="$t('tunnel:k8s.port')" class="fw-port">
          <el-input v-model="model.port" :placeholder="port" data-k8s-port />
        </el-form-item>
      </div>
      <div v-if="listError" class="fw-help" data-k8s-list-error>{{ $t('tunnel:k8s.listFailed', { error: listError }) }}</div>
      <div class="fw-help">{{ $t('tunnel:k8s.help') }}</div>
    </div>
  </section>
</template>

<style scoped>
.fw { border: 1px solid var(--nm-border-soft); border-radius: 4px; background: var(--nm-bg-elev); margin-top: 10px; }
.fw-head { display: flex; align-items: center; gap: 10px; padding: 10px 12px; }
.fw-head > div { display: flex; flex-direction: column; line-height: 1.3; min-width: 0; }
.fw-head strong { color: var(--nm-text-strong); font-weight: 600; }
.fw-head span { font-size: 11.5px; color: var(--nm-text-dim); }
.fw-body { padding: 4px 12px 10px; border-top: 1px solid var(--nm-border-soft); }
.fw-row { display: flex; gap: 10px; }
.fw-grow { flex: 1; min-width: 0; }
.fw-port { width: 110px; flex: none; }
.fw-help { font-size: 11.5px; color: var(--nm-text-dim); line-height: 1.4; margin: 2px 0 10px; }
.fw-missing { color: var(--nm-danger, #f14c4c); user-select: text; }
</style>
