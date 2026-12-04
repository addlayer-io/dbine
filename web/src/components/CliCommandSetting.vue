<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { ElMessage } from 'element-plus';
import { confirmBox } from '../composables/confirm';
import { useTranslation } from 'i18next-vue';
import { errorKind, errorMessage } from '../api/client';
import { cliCommandApi, type CliCommandStatus } from '../api/cliCommand';
import { cliAction } from '../composables/cliCommand';
import { tb } from '../i18n/backend';

// Settings › General: the `dbine` command in the terminal (docs/cli.md).
// macOS only: a link at /usr/local/bin/dbine to this copy of DBine, made
// after a confirmation (macOS may ask for an administrator's password). The
// other systems' installers put the command on the path themselves.

const { t } = useTranslation();
const status = ref<CliCommandStatus | null>(null);
const busy = ref(false);

onMounted(async () => {
  try { status.value = await cliCommandApi.status(); } catch { /* outside Tauri */ }
});

const action = computed(() => (status.value ? cliAction(status.value) : null));

const stateText = computed(() => {
  const s = status.value;
  if (!s) return '';
  if (s.blocked) return tb(s.blocked);
  switch (s.state) {
    case 'current': return t('settings:general.cliCurrent', { link: s.link });
    case 'other_copy': return t('settings:general.cliOtherCopy', { link: s.link });
    case 'foreign': return t('settings:general.cliForeign', { link: s.link });
    default: return '';
  }
});

const buttonLabel = computed(() => {
  switch (action.value) {
    case 'update': return t('settings:general.cliUpdate');
    case 'remove': return t('settings:general.cliRemove');
    default: return t('settings:general.cliInstall');
  }
});

async function act() {
  const s = status.value;
  const a = action.value;
  if (!s || !a || busy.value) return;
  const message = a === 'remove'
    ? t('settings:general.cliConfirmRemove', { link: s.link })
    : t('settings:general.cliConfirmInstall', { link: s.link, app: s.app });
  try {
    await confirmBox(message, t('settings:general.cliCommand'), {
      confirmButtonText: buttonLabel.value,
      cancelButtonText: t('common:cancel'),
      type: a === 'remove' ? 'warning' : 'info',
    });
  } catch {
    return;
  }
  busy.value = true;
  try {
    status.value = a === 'remove' ? await cliCommandApi.uninstall() : await cliCommandApi.install();
  } catch (e) {
    // Closing macOS's password prompt is an answer, not an error.
    if (errorKind(e) !== 'cancelled') ElMessage.error(errorMessage(e));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div v-if="status?.supported" class="cli-row">
    <div>
      <strong>{{ $t('settings:general.cliCommand') }}</strong>
      <span>{{ $t('settings:general.cliCommandHelp') }}</span>
      <span v-if="stateText" :class="{ 'cli-warn': status.blocked || status.state === 'foreign' }">{{ stateText }}</span>
    </div>
    <el-button :disabled="!action" :loading="busy" @click="act">{{ buttonLabel }}</el-button>
  </div>
</template>

<style scoped>
/* The settings rows' look (SettingsDialog.vue `.st-row`). */
.cli-row { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 12px 0; border-bottom: 1px solid var(--nm-border); }
.cli-row > div { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.cli-row strong { font-size: 13px; color: var(--nm-text-strong); font-weight: 500; }
.cli-row span { font-size: 12px; color: var(--nm-text-dim); }
.cli-row span.cli-warn { color: var(--nm-warn-fg); }
</style>
