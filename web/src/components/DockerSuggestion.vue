<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { ElMessage, ElMessageBox } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { tb } from '../i18n/backend';
import { errorMessage } from '../api/client';
import { useConnectionsStore } from '../stores/connections';
import { useSettingsStore } from '../stores/settings';
import { importOfferPending } from '../composables/firstRun';
import { initWindowRole } from '../composables/windowRole';
import { TELEMETRY_CONSENT, TELEMETRY_NOTICE, trackDialogOpened, trackFeature } from '../composables/telemetry';
import {
  DOCKER_AUTO, DOCKER_DISMISSED, afterAnswer, anotherDialogOpen, offered, pickState, type DockerItem,
} from '../composables/dockerDetect';
import EngineIcon from './EngineIcon.vue';

// At startup, the databases running in local containers that aren't in
// DBine yet: "Se detectaron estas bases locales… ¿Querés importarlas?". The
// check runs in the background a moment after the window opens, after the
// first launch's offers (ImportSuggestion, TelemetryConsent), and only in
// the primary window; with Docker missing or stopped nothing shows. It
// never opens over another dialog. Configuración › General turns it off.

interface Item extends DockerItem { host: string }

const settings = useSettingsStore();
const conns = useConnectionsStore();
const { t } = useTranslation();

const open = ref(false);
const items = ref<Item[]>([]);
const picked = ref<Set<string>>(new Set());
const dontAsk = ref(true);
const importing = ref(false);

const state = computed(() => pickState(picked.value, items.value));
const driverName = (id: string) => conns.drivers.find((d) => d.id === id)?.name ?? id;

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
const enabled = () => settings.get<boolean>(DOCKER_AUTO, true);
/** The first launch's own offers are still to answer. */
const firstRunBusy = () =>
  importOfferPending.value
  || (settings.get<boolean | null>(TELEMETRY_CONSENT, null) === null && !settings.get<boolean>(TELEMETRY_NOTICE, false));

function until(ok: () => boolean): Promise<void> {
  if (ok()) return Promise.resolve();
  return new Promise((resolve) => {
    const stop = watch(ok, (v) => { if (v) { stop(); resolve(); } });
  });
}

async function evaluate() {
  if (!enabled() || !(await initWindowRole()).primary) return;
  await until(() => !firstRunBusy());
  // Not over the window opening nor the first thing the user does.
  await sleep(3000);
  if (!enabled()) return;
  let found: Item[];
  try {
    const r = await invoke<{ items: Item[] }>('import_connections_scan', { args: { source: 'docker', path: null, text: null } });
    found = offered(r.items, settings.get<string[]>(DOCKER_DISMISSED, []));
  } catch {
    // No Docker, or not running: nothing to offer (the backend logs why).
    return;
  }
  if (!found.length) return;
  // Wait for whatever dialog is open (for a while; next start otherwise).
  for (let i = 0; anotherDialogOpen(); i++) {
    if (i >= 120) return;
    await sleep(5000);
  }
  if (!enabled()) return;
  items.value = found;
  picked.value = new Set(found.map((i) => i.key));
  open.value = true;
  trackDialogOpened('dockerDetect');
}

function toggleAll(v: boolean) {
  picked.value = new Set(v ? items.value.map((i) => i.key) : []);
}
function toggle(i: Item, v: boolean) {
  const next = new Set(picked.value);
  if (v) next.add(i.key); else next.delete(i.key);
  picked.value = next;
}

function finish(imported: string[]) {
  settings.set(DOCKER_DISMISSED, afterAnswer(settings.get<string[]>(DOCKER_DISMISSED, []), items.value, imported, dontAsk.value));
  open.value = false;
}

async function doImport() {
  if (!picked.value.size) return;
  importing.value = true;
  const keys = [...picked.value];
  try {
    const r = await invoke<{ imported: number; folders: number; failed: [string, string][] }>('import_connections_apply', {
      args: { source: 'docker', path: null, text: null, keys, passwords: true },
    });
    await conns.load();
    if (r.imported) trackFeature('docker_import');
    ElMessage.success(t('importConnections:imported', { count: r.imported }));
    finish(keys);
    if (r.failed.length) {
      await ElMessageBox.alert(r.failed.map(([n, e]) => `${n}: ${tb(e)}`).join('\n'), t('importConnections:failedTitle'), { confirmButtonText: t('importConnections:gotIt') }).catch(() => {});
    }
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    importing.value = false;
  }
}

function notNow() {
  if (open.value) finish([]);
}

watch(() => settings.loaded, (l) => { if (l) void evaluate(); }, { immediate: true });
</script>

<template>
  <el-dialog :model-value="open" :title="$t('importConnections:docker.title')" width="640px" append-to-body :close-on-click-modal="false" @close="notNow">
    <p class="ds-text">{{ $t('importConnections:docker.found') }}</p>
    <el-checkbox class="ds-all" :model-value="state === 'all'" :indeterminate="state === 'some'" @change="(v: any) => toggleAll(!!v)">
      {{ $t('importConnections:docker.selectAll') }}
    </el-checkbox>
    <div class="ds-table">
      <div class="ds-row ds-head">
        <span />
        <span>{{ $t('importConnections:docker.container') }}</span>
        <span>{{ $t('importConnections:columns.engine') }}</span>
        <span>{{ $t('importConnections:docker.image') }}</span>
        <span>{{ $t('importConnections:docker.port') }}</span>
      </div>
      <div v-for="i in items" :key="i.key" class="ds-row">
        <el-checkbox :model-value="picked.has(i.key)" @change="(v: any) => toggle(i, !!v)" />
        <span class="ds-name"><EngineIcon :id="i.driver" :name="driverName(i.driver)" :size="16" /><span class="ds-ellipsis" :title="i.name">{{ i.name }}</span></span>
        <span class="ds-ellipsis">{{ driverName(i.driver) }}</span>
        <span class="ds-ellipsis nm-muted" :title="i.source_kind">{{ i.source_kind }}</span>
        <span class="ds-ellipsis nm-muted" :title="i.host">{{ i.port || i.host || '—' }}</span>
      </div>
    </div>
    <p class="ds-question">{{ $t('importConnections:docker.question') }}</p>
    <p class="ds-text nm-muted">{{ $t('importConnections:docker.hint') }}</p>
    <template #footer>
      <div class="ds-footer">
        <el-checkbox v-model="dontAsk">{{ $t('importConnections:docker.dontAsk') }}</el-checkbox>
        <div class="nm-spacer" />
        <el-button @click="notNow">{{ $t('importConnections:suggestion.notNow') }}</el-button>
        <el-button type="primary" :disabled="!picked.size" :loading="importing" @click="doImport">
          {{ $t('importConnections:importN', { n: picked.size || '' }) }}
        </el-button>
      </div>
    </template>
  </el-dialog>
</template>

<style scoped>
.ds-text { margin: 0 0 10px; line-height: 1.5; }
.ds-all { margin-bottom: 4px; }
.ds-question { margin: 12px 0 4px; font-weight: 600; color: var(--nm-text-strong); }
.ds-table { max-height: 46vh; overflow-y: auto; border: 1px solid var(--nm-border); border-radius: 6px; }
.ds-row {
  display: grid; grid-template-columns: 28px minmax(0, 1.6fr) minmax(0, 1fr) minmax(0, 1.6fr) 64px;
  align-items: center; gap: 8px; padding: 3px 10px; font-size: 12.5px; border-bottom: 1px solid var(--nm-border-soft);
}
.ds-row:last-child { border-bottom: none; }
.ds-row :deep(.el-checkbox) { margin-right: 0; height: 22px; }
.ds-head { position: sticky; top: 0; z-index: 1; background: var(--ide-sidebar); font-weight: 600; color: var(--nm-text-strong); }
.ds-name { display: flex; align-items: center; gap: 6px; min-width: 0; }
.ds-ellipsis { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; min-width: 0; }
.ds-footer { display: flex; align-items: center; gap: 8px; }
</style>
