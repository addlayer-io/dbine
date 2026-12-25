<script setup lang="ts">
import { computed } from 'vue';
import type { NetworkTools } from '../api/forwards';
import { SSM_LOCAL_DOC, serverHost, ssmDocument, type SsmValues } from '../composables/networkForward';

// AWS Systems Manager Session Manager port forwarding (docs/networking.md):
// DBine runs `aws ssm start-session` with the user's AWS profile and points
// the driver at the local port. Settings are the connection's `ssm.*`
// options; no secrets.

const model = defineModel<SsmValues>({ required: true });
const props = defineProps<{
  /** The connection's server and port, as the General tab has them. */
  host: string;
  port: string;
  tools: NetworkTools | null;
}>();

const doc = computed(() => ssmDocument(props.host));
const missing = computed(() => {
  const t = props.tools;
  if (!t) return [];
  const out: string[] = [];
  if (!t.aws) out.push('aws');
  if (!t.ssm_plugin) out.push('plugin');
  return out;
});
</script>

<template>
  <section class="fw" :class="{ on: model.enabled }" data-ssm-section>
    <header class="fw-head">
      <el-switch v-model="model.enabled" size="small" data-ssm-switch />
      <div>
        <strong>{{ $t('tunnel:ssm.title') }}</strong>
        <span>{{ $t('tunnel:ssm.subtitle') }}</span>
      </div>
    </header>
    <div v-if="model.enabled" class="fw-body">
      <div v-if="tools?.sandboxed" class="fw-help fw-missing">{{ $t('tunnel:sandboxed') }}</div>
      <template v-else>
        <div v-if="missing.includes('aws')" class="fw-help fw-missing" data-ssm-missing-aws>{{ $t('tunnel:ssm.missingAws') }}</div>
        <div v-if="missing.includes('plugin')" class="fw-help fw-missing" data-ssm-missing-plugin>{{ $t('tunnel:ssm.missingPlugin') }}</div>
      </template>
      <el-form-item :label="$t('tunnel:ssm.target')" required>
        <el-input v-model="model.target" placeholder="i-0123456789abcdef0" data-ssm-target />
      </el-form-item>
      <div class="fw-row">
        <el-form-item :label="$t('tunnel:ssm.profile')" class="fw-grow">
          <el-input v-model="model.profile" :placeholder="$t('tunnel:ssm.profilePlaceholder')" />
        </el-form-item>
        <el-form-item :label="$t('tunnel:ssm.region')" class="fw-grow">
          <el-input v-model="model.region" :placeholder="$t('tunnel:ssm.regionPlaceholder')" />
        </el-form-item>
      </div>
      <div class="fw-doc" data-ssm-document>
        <span class="fw-doc-label">{{ $t('tunnel:ssm.document') }}</span>
        <code>{{ doc }}</code>
        <span class="fw-doc-what">{{ doc === SSM_LOCAL_DOC ? $t('tunnel:ssm.toNode', { port: port || '—' }) : $t('tunnel:ssm.toHost', { host: serverHost(host), port: port || '—' }) }}</span>
      </div>
      <div class="fw-help">{{ $t('tunnel:ssm.permission') }}</div>
      <div class="fw-help">{{ $t('tunnel:ssm.help') }}</div>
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
.fw-help { font-size: 11.5px; color: var(--nm-text-dim); line-height: 1.4; margin: 2px 0 10px; }
.fw-missing { color: var(--nm-danger, #f14c4c); user-select: text; }
.fw-doc { display: flex; flex-wrap: wrap; align-items: baseline; gap: 4px 8px; font-size: 12px; margin: -4px 0 6px; }
.fw-doc-label { color: var(--nm-text-dim); }
.fw-doc code { color: var(--nm-text-strong); font-size: 11.5px; }
.fw-doc-what { color: var(--nm-text-dim); }
</style>
