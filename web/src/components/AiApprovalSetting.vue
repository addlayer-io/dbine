<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { aiApi, type AiApprovalSetting } from '../api/ai';
import { confirmNative } from '../native';

// Settings › AI: whether the AI asks before it changes data or structure
// (docs/ai-assistant.md, "Approvals"). It covers DBine's chat, MCP clients
// and the scheduled tasks' agent step. On by default; turning it off asks
// first, with what it means. A company may lock it on (DBine Enterprise).

const { t } = useTranslation();
const setting = ref<AiApprovalSetting>({ required: true, locked: false });
const busy = ref(false);

onMounted(async () => {
  try { setting.value = await aiApi.approvalSetting(); } catch { /* outside Tauri */ }
});

async function change(required: boolean) {
  if (busy.value) return;
  if (!required && !(await confirmNative(t('ai:approvalSetting.offConfirm'), {
    title: t('ai:approvalSetting.offTitle'), okLabel: t('ai:approvalSetting.offOk'), kind: 'warning',
  }))) return;
  busy.value = true;
  try {
    setting.value = await aiApi.setApprovalSetting(required);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div class="aas">
    <el-switch
      :model-value="setting.required" :disabled="setting.locked || busy"
      :active-text="$t('ai:approvalSetting.label')" @update:model-value="(v: string | number | boolean) => change(!!v)"
    />
    <p class="aas-note">{{ $t('ai:approvalSetting.help') }}</p>
    <p v-if="setting.locked" class="aas-note">{{ $t('ai:approvalSetting.locked') }}</p>
    <p v-else-if="!setting.required" class="aas-note aas-off">{{ $t('ai:approvalSetting.offNote') }}</p>
  </div>
</template>

<style scoped>
.aas { margin: 4px 0 16px; padding-bottom: 12px; border-bottom: 1px solid var(--nm-border-soft); }
.aas-note { margin: 8px 0 0; font-size: 12px; color: var(--nm-text-dim); }
.aas-off { color: var(--nm-warning); }
</style>
