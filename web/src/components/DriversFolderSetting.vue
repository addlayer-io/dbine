<script setup lang="ts">
import { onMounted, ref } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { useTranslation } from 'i18next-vue';
import { ElMessage } from 'element-plus';
import { errorMessage } from '../api/client';

// Settings › General: the folder with the drivers' executables, for a machine
// without internet (docs/on-demand-drivers.md › Offline). With it DBine
// downloads and updates nothing. Kept on this machine only: it isn't part of
// the preferences that sync.

const { t } = useTranslation();
const folder = ref('');

onMounted(async () => {
  try { folder.value = (await invoke<string | null>('get_drivers_dir')) ?? ''; } catch { /* not set */ }
});

async function save(path: string | null) {
  try {
    await invoke('set_drivers_dir', { path });
    folder.value = path ?? '';
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

async function choose() {
  let picked: string | string[] | null = null;
  try { picked = await openDialog({ directory: true, title: t('settings:general.driversFolder') }); } catch { return; }
  if (typeof picked === 'string' && picked) await save(picked);
}
</script>

<template>
  <div class="df-row">
    <div>
      <strong>{{ $t('settings:general.driversFolder') }}</strong>
      <span>{{ $t('settings:general.driversFolderHelp') }}</span>
    </div>
    <el-input
      :model-value="folder"
      :placeholder="$t('settings:general.driversFolderPlaceholder')"
      :aria-label="$t('settings:general.driversFolder')"
      readonly
      clearable
      style="width: 260px"
      @clear="save(null)"
    >
      <template #append>
        <el-button :aria-label="$t('settings:general.driversFolderChoose')" @click="choose">…</el-button>
      </template>
    </el-input>
  </div>
</template>

<style scoped>
/* The settings rows' look (SettingsDialog.vue `.st-row`). */
.df-row { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 12px 0; border-bottom: 1px solid var(--nm-border); }
.df-row > div { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.df-row strong { font-size: 13px; color: var(--nm-text-strong); font-weight: 500; }
.df-row span { font-size: 12px; color: var(--nm-text-dim); }
</style>
