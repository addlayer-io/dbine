<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { useSettingsStore } from '../stores/settings';
import {
  TELEMETRY_CONSENT, TELEMETRY_NOTICE, newDayOfUse, trackAppStarted,
} from '../composables/telemetry';
import { initWindowRole } from '../composables/windowRole';
import { importOfferPending } from '../composables/firstRun';

// Telemetry is on by default. Once, this notice tells what's sent and that
// Configuración › General turns it off; it doesn't ask. Both the choice and
// the notice being seen are preferences (they travel with the cloud backup).

const settings = useSettingsStore();
const open = ref(false);

const noticeDue = () =>
  settings.get<boolean | null>(TELEMETRY_CONSENT, null) === null && !settings.get<boolean>(TELEMETRY_NOTICE, false);

watch(() => settings.loaded, async (l) => {
  if (!l) return;
  // The notice still due: the first launch after installing.
  trackAppStarted(noticeDue());
  // Not for whoever already chose (an earlier version asked), and only in
  // the primary window: another one opened meanwhile doesn't repeat it.
  if (!noticeDue() || !(await initWindowRole()).primary) return;
  // A moment after opening, not over the first thing the user does, and
  // after the offer to import connections (the first launch starts there).
  setTimeout(() => {
    if (!importOfferPending.value) { if (noticeDue()) open.value = true; return; }
    const stop = watch(importOfferPending, (p) => { if (!p) { stop(); if (noticeDue()) open.value = true; } });
  }, 2500);
}, { immediate: true });

// A new day with DBine still open counts like opening it: on the first click
// or key of the day, `app_started` goes again (newDayOfUse).
function onActivity() {
  newDayOfUse();
}
const listen = { capture: true, passive: true };
onMounted(() => {
  window.addEventListener('pointerdown', onActivity, listen);
  window.addEventListener('keydown', onActivity, listen);
});
onBeforeUnmount(() => {
  window.removeEventListener('pointerdown', onActivity, listen);
  window.removeEventListener('keydown', onActivity, listen);
});

function close() {
  open.value = false;
  settings.set(TELEMETRY_NOTICE, true);
}
</script>

<template>
  <el-dialog :model-value="open" width="480px" append-to-body :close-on-click-modal="false" :close-on-press-escape="false" :show-close="false">
    <div class="tc-body">
      <h3>{{ $t('telemetry:consent.title') }}</h3>
      <p>{{ $t('telemetry:consent.text') }}</p>
      <ul>
        <li>{{ $t('telemetry:consent.sent') }}</li>
        <li>{{ $t('telemetry:consent.notSent') }}</li>
      </ul>
      <p class="tc-muted">{{ $t('telemetry:consent.change') }}</p>
    </div>
    <template #footer>
      <el-button type="primary" @click="close">{{ $t('telemetry:consent.ok') }}</el-button>
    </template>
  </el-dialog>
</template>

<style scoped>
.tc-body { padding: 4px 8px 0; }
.tc-body h3 { margin: 0 0 10px; font-size: 16px; color: var(--nm-text-strong); }
.tc-body p { margin: 0 0 8px; line-height: 1.55; }
.tc-body ul { margin: 0 0 10px; padding-left: 18px; line-height: 1.55; }
.tc-body li { margin-bottom: 4px; }
.tc-muted { color: var(--nm-text-muted); font-size: 12.5px; }
</style>
