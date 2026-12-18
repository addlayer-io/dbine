<script setup lang="ts">
import { computed } from 'vue';
import type { AiProviderKind } from '../api/ai';
import { modelName } from '../composables/aiModels';
import { tb } from '../i18n/backend';
import { useAiStore } from '../stores/ai';

// The model the AI uses, among the providers that are ready: in the chat's
// header and in Settings › AI assistant. Nothing while none is.

const ai = useAiStore();
const value = computed({
  get: () => (ai.provider ? `${ai.provider.kind}|${ai.model ?? ''}` : ''),
  set: (v: string) => {
    const [kind, ...rest] = v.split('|');
    ai.choose(kind as AiProviderKind, rest.join('|'));
  },
});
</script>

<template>
  <el-select v-if="ai.provider" v-model="value" size="small" :aria-label="$t('ai:api.model')" :title="`${tb(ai.provider.label)} · ${tb(ai.provider.status)}`">
    <el-option-group v-for="p in ai.usable" :key="p.kind" :label="tb(p.label)">
      <el-option v-for="m in p.models" :key="p.kind + m.id" :value="`${p.kind}|${m.id}`" :label="modelName(p, m)">
        <span>{{ modelName(p, m) }}</span>
        <span v-if="m.detail" class="ams-detail">{{ tb(m.detail) }}</span>
      </el-option>
    </el-option-group>
  </el-select>
</template>

<style scoped>
.ams-detail { float: right; margin-left: 12px; color: var(--nm-text-dim); font-size: 11px; }
</style>
