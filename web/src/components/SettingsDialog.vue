<script lang="ts">
import { wakeAll } from '../composables/pauseRuns';
import { ref as moduleRef, shallowRef as moduleShallowRef } from 'vue';
import type { TaskHandle as ModuleTaskHandle } from '../stores/tasks';
import type { ResultsStatus } from '../api/types';

// The sync operation in flight and its task, outside the component: the
// dialog is destroy-on-close and the operation (a task) outlives it.
const busy = moduleRef<string | null>(null);
const task = moduleShallowRef<ModuleTaskHandle | null>(null);
</script>

<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { confirmBox } from '../composables/confirm';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { invoke } from '@tauri-apps/api/core';
import { api, errorKind, errorMessage } from '../api/client';
import { driversApi, type DriverPackage } from '../api/drivers';
import { syncApi, type LocalBackup, type ProviderKind, type RemoteInfo, type SyncAction } from '../api/sync';
import { COPY_FORMATS, type CopyFormat } from '../composables/copyFormats';
import { DOCKER_AUTO } from '../composables/dockerDetect';
import { useSettingsStore } from '../stores/settings';
import { useConnectionsStore } from '../stores/connections';
import { powerbiAdminApi } from '../api/powerbiAdmin';
import { LINEAGE_PRECOMPUTE_SETTING } from '../composables/lineageOpen';
import { useTranslation } from 'i18next-vue';
import { LANGUAGES, SETTING_KEY, language, locale, setLanguage, type Lang } from '../i18n';
import { tb } from '../i18n/backend';
import { useSyncStore } from '../stores/sync';
import { useUiStore } from '../stores/ui';
import { runTask, type TaskHandle } from '../stores/tasks';
import DriversSettings from './DriversSettings.vue';
import LintSettings from './LintSettings.vue';
import FormatSettings from './FormatSettings.vue';
import SnippetSettings from './SnippetSettings.vue';
import ShortcutSettings from './ShortcutSettings.vue';
import { VIM_SETTING } from '../composables/commands';
import { RUN_LENS_SETTING } from '../composables/resultNames';
import { AUTO_ALIAS_SETTING } from '../composables/autoAlias';
import { GRID_TYPES_KEY } from '../composables/gridHeader';
import MailSettings from './MailSettings.vue';
import McpSettings from './McpSettings.vue';
import AiApprovalSetting from './AiApprovalSetting.vue';
import AiProvidersSettings from './AiProvidersSettings.vue';
import CliCommandSetting from './CliCommandSetting.vue';
import DuckdbExtensionRepoSetting from './DuckdbExtensionRepoSetting.vue';
import { GLOBAL_INSTRUCTIONS } from '../composables/contexts';
import MapSettings from './MapSettings.vue';
import NotebookSettings from './notebook/NotebookSettings.vue';
import DevicesSettings from './DevicesSettings.vue';
import SecretAccountsSettings from './SecretAccountsSettings.vue';
import SshProfilesSettings from './SshProfilesSettings.vue';
import LineageSourcesSettings from './LineageSourcesSettings.vue';
import LogSettings from './LogSettings.vue';
import { checkForUpdateNow, checkingForUpdate, formatBytes } from '../composables/updates';
import { ALL_ROWS } from '../composables/queryControls';
import { VIEWER_LIMIT_DEFAULT, VIEWER_LIMIT_KEY, VIEWER_LIMIT_MAX, VIEWER_LIMIT_MIN, viewerLimitBytes } from '../composables/cellValue';
import { KEPT_RESULTS_DEFAULT, KEPT_RESULTS_OPTIONS, KEPT_RESULTS_SETTING, keptLimit } from '../composables/resultRuns';
import {
  KEEP_RESULTS_SETTING, RESULTS_SPACE_DEFAULT, RESULTS_SPACE_OPTIONS, RESULTS_SPACE_SETTING, keepResults, noteResultsClear, resultsSpace,
} from '../composables/resultsStore';

import { isMac } from '../composables/shortcuts';
import {
  FONT_SIZES, ZOOM_LEVELS, editorFontSize, gridFontSize, setEditorFontSize, setGridFontSize, setThemePref, themePref, zoom, zoomStep,
  type ThemePref,
} from '../composables/appearance';

// Configuración (⌘,): preferences and the cloud backup (docs/sync.md).

const ui = useUiStore();
const { t } = useTranslation();
const settings = useSettingsStore();

/** The app's language: applies at once and syncs to the other machines. */
async function pickLanguage(code: Lang) {
  await setLanguage(code);
  await settings.set(SETTING_KEY, code);
}
const sync = useSyncStore();
function openSupport() {
  invoke('open_support_page').catch((e) => ElMessage.error(errorMessage(e)));
}

const visible = computed({
  get: () => ui.settingsSection !== null,
  set: (v) => { if (!v) ui.closeSettings(); },
});
// The text for every chat (Settings › AI assistant), saved as it's written.
const globalInstructions = ref(settings.get<string>(GLOBAL_INSTRUCTIONS, ''));
watch(() => settings.get<string>(GLOBAL_INSTRUCTIONS, ''), (v) => { if (!instructionsTimer) globalInstructions.value = v; });
let instructionsTimer: ReturnType<typeof setTimeout> | undefined;
function saveGlobalInstructions() {
  if (!instructionsTimer) return;
  clearTimeout(instructionsTimer);
  instructionsTimer = undefined;
  settings.set(GLOBAL_INSTRUCTIONS, globalInstructions.value);
}
function onGlobalInstructions(v: string) {
  globalInstructions.value = v;
  clearTimeout(instructionsTimer);
  instructionsTimer = setTimeout(saveGlobalInstructions, 500);
}
onBeforeUnmount(saveGlobalInstructions);

const section = computed({
  get: () => ui.settingsSection ?? 'general',
  set: (v) => ui.openSettings(v),
});

// -- general ------------------------------------------------------------------------
const copyFormat = computed({
  get: () => settings.get<CopyFormat>('grid.copyFormat', 'tsv'),
  set: (v) => settings.set('grid.copyFormat', v),
});
const maxRows = computed({
  get: () => settings.get<number>('query.maxRows', 5000),
  set: (v) => settings.set('query.maxRows', v),
});
/** MiB the value viewer reads at most when it brings a cut value whole (composables/cellValue.ts). */
const viewerLimit = computed({
  get: () => viewerLimitBytes(settings.get<unknown>(VIEWER_LIMIT_KEY, VIEWER_LIMIT_DEFAULT)) / 2 ** 20,
  set: (v: number | undefined) => settings.set(VIEWER_LIMIT_KEY, v ?? VIEWER_LIMIT_DEFAULT),
});
/** Unpinned results a query editor keeps (composables/resultRuns.ts). */
const keptResults = computed({
  get: () => keptLimit(settings.get<unknown>(KEPT_RESULTS_SETTING, KEPT_RESULTS_DEFAULT)),
  set: (v) => settings.set(KEPT_RESULTS_SETTING, v),
});
const keptOptions = computed(() => {
  const v = keptResults.value;
  return KEPT_RESULTS_OPTIONS.includes(v) ? KEPT_RESULTS_OPTIONS : [...KEPT_RESULTS_OPTIONS, v].sort((a, b) => a - b);
});
/** Results kept on disk, encrypted (docs/results-store.md): turning it off
 *  deletes what's stored. */
const keepOnClose = computed({
  get: () => keepResults(settings.get<unknown>(KEEP_RESULTS_SETTING, true)),
  set: (v: boolean) => {
    void settings.set(KEEP_RESULTS_SETTING, v);
    if (!v) void clearStoredResults(false);
  },
});
const resultsSpaceValue = computed({
  get: () => resultsSpace(settings.get<unknown>(RESULTS_SPACE_SETTING, RESULTS_SPACE_DEFAULT)),
  set: (v: number) => settings.set(RESULTS_SPACE_SETTING, v),
});
const resultsSpaceOptions = computed(() => {
  const v = resultsSpaceValue.value;
  return RESULTS_SPACE_OPTIONS.includes(v) ? RESULTS_SPACE_OPTIONS : [...RESULTS_SPACE_OPTIONS, v].sort((a, b) => a - b);
});
const resultsStatus = ref<ResultsStatus | null>(null);
async function loadResultsStatus() {
  try { resultsStatus.value = await api.resultsStatus(); } catch { resultsStatus.value = null; }
}
watch(visible, (v) => { if (v) void loadResultsStatus(); }, { immediate: true });
async function clearStoredResults(ask = true) {
  if (ask) {
    try {
      await confirmBox(t('settings:general.clearResultsConfirm'), t('settings:general.clearResultsTitle'), {
        type: 'warning', confirmButtonText: t('settings:general.clearResultsOk'), cancelButtonText: t('common:cancel'),
      });
    } catch { return; }
  }
  try {
    // Paused editors have those rows only there: they read them back first.
    await wakeAll();
    // A run going on now doesn't store its results when it ends.
    noteResultsClear();
    await api.resultsClear();
    if (ask) ElMessage.success(t('settings:general.clearResultsDone'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
  await loadResultsStatus();
}
const MAX_ROWS = [100, 500, 1000, 5000, 10000, 50000, 100000];
/** The presets, plus a number picked in the status bar (QueryStatusItems)
 *  so the select shows it instead of the raw value. "All" is ALL_ROWS. */
const maxRowsOptions = computed(() => {
  const v = maxRows.value;
  return MAX_ROWS.includes(v) || v >= ALL_ROWS ? MAX_ROWS : [...MAX_ROWS, v].sort((a, b) => a - b);
});
/** The running app's version ("Versión instalada"). */
const appVersion = ref('');
if ('__TAURI_INTERNALS__' in window) {
  import('@tauri-apps/api/app').then(({ getVersion }) => getVersion()).then((v) => { appVersion.value = v; }).catch(() => {});
}
/** Appearance: applied at once (composables/appearance.ts). */
const THEMES: ThemePref[] = ['system', 'dark', 'light'];
const theme = computed({ get: () => themePref.value, set: (v: ThemePref) => setThemePref(v) });
const editorFont = computed({ get: () => editorFontSize.value, set: (v: number) => setEditorFontSize(v) });
const gridFont = computed({ get: () => gridFontSize.value, set: (v: number) => setGridFontSize(v) });
const zoomPct = computed(() => `${Math.round(zoom.value * 100)} %`);
const zoomMod = isMac ? '⌘' : 'Ctrl';
/** Explorer: schemas as a tree level (ExplorerSidebar) or one qualified list. */
const lineageModelTimeout = computed({
  get: () => settings.get<number>('lineage_model_timeout_secs', 180),
  set: (v: number | null) => settings.set('lineage_model_timeout_secs', v ?? 180),
});
const lineageScanParallel = computed({
  get: () => settings.get<number>('lineage_scan_parallel', 4),
  set: (v: number | null) => settings.set('lineage_scan_parallel', v ?? 4),
})
const lineageOpenTimeout = computed({
  get: () => settings.get<number>('lineage_open_timeout_secs', 900),
  set: (v: number | null) => settings.set('lineage_open_timeout_secs', v ?? 900),
});
const lineageSearchBudget = computed({
  get: () => settings.get<number>('lineage_search_budget_secs', 900),
  set: (v: number | null) => settings.set('lineage_search_budget_secs', v ?? 900),
});
const lineagePrecompute = computed({
  get: () => settings.get<boolean>(LINEAGE_PRECOMPUTE_SETTING, true),
  set: (v: boolean) => settings.set(LINEAGE_PRECOMPUTE_SETTING, v),
});
// Power BI's admin API: on unless turned off; the consent is asked on request, per connection.
const lineagePbiAdminScan = computed({
  get: () => settings.get<boolean>('lineage_pbi_admin_scan', true),
  set: (v: boolean) => settings.set('lineage_pbi_admin_scan', v),
});
const connectionsStore = useConnectionsStore();
const powerBiConnections = computed(() => connectionsStore.list.filter((c) => c.config.driver === 'powerbi'));
const authorizing = ref<string | null>(null);
async function authorizePbiAdmin(id: string) {
  authorizing.value = id;
  try {
    await powerbiAdminApi.authorize(id);
    ElMessage.success(t('settings:general.lineagePbiAdminAuthorized'));
  } catch (e) {
    // Entra's refusal (not an administrator) in plain words: nothing else is affected.
    ElMessage.warning(errorMessage(e));
  } finally {
    authorizing.value = null;
  }
}
async function clearLineageCache() {
  try {
    await api.lineageCacheClear(null);
    ElMessage.success(t('settings:general.lineageCacheCleared'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
const groupBySchema = computed({
  get: () => settings.get<boolean>('explorer.groupBySchema', true),
  set: (v) => settings.set('explorer.groupBySchema', v),
});
/** The installation's id in the update check (`updates.sendInstallId`): on unless `false`. */
const sendInstallId = computed({
  get: () => settings.get<boolean | null>('updates.sendInstallId', null) !== false,
  set: (v) => settings.set('updates.sendInstallId', v),
});
/** Look for databases in local containers at startup (DockerSuggestion). */
const dockerDetect = computed({
  get: () => settings.get<boolean>(DOCKER_AUTO, true),
  set: (v) => settings.set(DOCKER_AUTO, v),
});
/** A system notification when a long editor query ends with DBine not in
 *  front (src-tauri/src/query_notice.rs); the phones use the same time. */
const longQueryNotice = computed({
  get: () => settings.get<boolean>('query.longNotice', true) !== false,
  set: (v) => settings.set('query.longNotice', v),
});
const longQuerySecs = computed({
  get: () => settings.get<number>('query.longNoticeSecs', 10),
  set: (v: number | null) => settings.set('query.longNoticeSecs', v ?? 10),
});

/** "Modo Vim en el editor": every code editor follows it at once. */
const vimMode = computed({
  get: () => settings.get<boolean>(VIM_SETTING, false),
  set: (v) => settings.set(VIM_SETTING, v),
});
/** "Agregar alias automáticamente": a table completed after FROM or JOIN
 *  gets an alias (on unless turned off). */
const autoAlias = computed({
  get: () => settings.get<boolean>(AUTO_ALIAS_SETTING, true) !== false,
  set: (v) => settings.set(AUTO_ALIAS_SETTING, v),
});
/** "▶ Ejecutar" over each statement of a query editor (on unless turned off). */
const runLens = computed({
  get: () => settings.get<boolean>(RUN_LENS_SETTING, true) !== false,
  set: (v) => settings.set(RUN_LENS_SETTING, v),
});
/** Each column's data type under its name in the grids (on unless turned off). */
const gridTypes = computed({
  get: () => settings.get<boolean>(GRID_TYPES_KEY, true) !== false,
  set: (v) => settings.set(GRID_TYPES_KEY, v),
});

// -- drivers ------------------------------------------------------------------------
// Only a build with downloadable drivers has the section (a dev build carries
// them all inside).
const driverPackages = ref<DriverPackage[] | null>(null);
async function loadDrivers() {
  try {
    const r = await driversApi.packages();
    driverPackages.value = r.on_demand ? r.packages : null;
  } catch {
    driverPackages.value = null;
  }
}
watch(visible, (v) => { if (v) loadDrivers(); }, { immediate: true });

// -- sync ---------------------------------------------------------------------------

const info = computed(() => sync.info);
const cfg = computed(() => info.value?.config ?? null);
const providerLabel = computed(() => tb(info.value?.providers.find((p) => p.kind === cfg.value?.provider)?.label ?? ''));
/** Signed in / folder picked, first upload or restore still to do. */
const pendingSetup = computed(() => !!cfg.value?.provider && !cfg.value.enabled);

const connecting = ref<ProviderKind | null>(null);
const remote = ref<RemoteInfo | null>(null);

async function connect(kind: ProviderKind) {
  let folder: string | null = null;
  if (kind === 'folder') {
    const picked = await openDialog({ directory: true, title: t('settings:sync.folderDialogTitle') });
    if (!picked || Array.isArray(picked)) return;
    folder = picked;
  }
  connecting.value = kind;
  try {
    const r = await syncApi.connect(kind, folder);
    remote.value = r.remote;
    resetForm();
    await sync.refresh();
  } catch (e) {
    if (errorKind(e) !== 'cancelled') ElMessage.error(errorMessage(e));
  } finally {
    connecting.value = null;
  }
}
function cancelConnect() { syncApi.cancelConnect(); }

// Passphrase forms.
const form = reactive({ pass: '', confirm: '', understood: false, replace: false, current: '', next: '', nextConfirm: '' });
function resetForm() {
  Object.assign(form, { pass: '', confirm: '', understood: false, replace: false, current: '', next: '', nextConfirm: '' });
}
const MIN = 10;
function strength(p: string): { label: string; pct: number; color: string } {
  let score = 0;
  if (p.length >= MIN) score++;
  if (p.length >= 16) score++;
  if (p.length >= 24) score++;
  if (/[a-z]/.test(p) && /[A-Z]/.test(p)) score++;
  if (/\d/.test(p)) score++;
  if (/[^\w\s]/.test(p) || /\s/.test(p.trim())) score++;
  if (p.length < MIN) return { label: t('settings:sync.strength.min', { min: MIN }), pct: Math.min(30, p.length * 3), color: 'var(--nm-danger)' };
  if (score <= 2) return { label: t('settings:sync.strength.ok'), pct: 45, color: 'var(--nm-warning)' };
  if (score <= 4) return { label: t('settings:sync.strength.good'), pct: 75, color: 'var(--nm-success)' };
  return { label: t('settings:sync.strength.veryGood'), pct: 100, color: 'var(--nm-success)' };
}
const newOk = computed(() => form.pass.length >= MIN && form.pass === form.confirm && form.understood);

function describe(a: SyncAction): string {
  if (a.action === 'up_to_date') return t('settings:sync.result.upToDate');
  if (a.action === 'uploaded') return a.previous_kept ? t('settings:sync.result.uploadedKept') : t('settings:sync.result.uploaded');
  return t(a.local_backup ? 'settings:sync.result.restoredLocal' : 'settings:sync.result.restored', { device: a.device });
}

// Operations that talk to the provider (upload, download, re-encrypt) run as
// tasks (stores/tasks.ts): they show in Tareas, go on if the dialog closes
// ("Seguir en segundo plano") and then notify when they end. The sync backend
// has no cancel path, so they offer no Cancelar. Local, instant ones (saving
// the passphrase, forgetting the provider) stay inline.
let alive = true;
onBeforeUnmount(() => {
  alive = false;
  if (busy.value) task.value?.background();
});
function toBackground() {
  task.value?.background();
  visible.value = false;
}

interface ActOptions {
  /** `tasks:settingsGit.sync.<key>`: run it as a task with that title. */
  task?: string;
  /** The success line (default: what the sync did). */
  done?: string;
}

async function act(label: string, fn: () => Promise<unknown>, opts: ActOptions = {}) {
  if (busy.value) return false;
  busy.value = label;
  const outcome = (r: unknown) =>
    opts.done ?? (r && typeof r === 'object' && 'action' in r ? describe(r as SyncAction) : undefined);
  let current: TaskHandle | null = null;
  try {
    let r: unknown;
    if (opts.task) {
      const started = runTask<unknown>({ kind: 'settings-sync', title: t(`tasks:settingsGit.sync.${opts.task}`), run: fn, summary: outcome });
      current = task.value = started.task;
      r = await started.promise;
    } else {
      r = await fn();
    }
    const note = outcome(r);
    if (note && alive) ElMessage.success(note);
    await sync.refresh();
    return true;
  } catch (e) {
    // In the background the task's notice carries the error.
    if (alive) ElMessage.error(errorMessage(e));
    await sync.refresh();
    return false;
  } finally {
    busy.value = null;
    if (current && task.value === current) task.value = null;
  }
}

async function setupUpload() {
  if (remote.value && form.replace) {
    try {
      await confirmBox(
        t('settings:sync.replaceConfirm', { device: remote.value.device, provider: providerLabel.value }),
        t('settings:sync.replaceTitle'), { confirmButtonText: t('settings:sync.replace'), cancelButtonText: t('common:cancel'), type: 'warning' },
      );
    } catch { return; }
  }
  if (await act('setup', () => syncApi.setup(form.pass, 'upload'), { task: 'setupUpload' })) { resetForm(); remote.value = null; }
}
async function setupRestore() {
  try {
    await confirmBox(
      t('settings:sync.restoreSetupConfirm'),
      t('settings:sync.restoreHere'), { confirmButtonText: t('settings:sync.restore'), cancelButtonText: t('common:cancel'), type: 'warning' },
    );
  } catch { return; }
  if (await act('setup', () => syncApi.setup(form.pass, 'restore'), { task: 'setupRestore' })) { resetForm(); remote.value = null; }
}

async function restoreNow() {
  try {
    await confirmBox(
      t('settings:sync.restoreNowConfirm', { provider: providerLabel.value }),
      t('settings:sync.restoreFromCloud'), { confirmButtonText: t('settings:sync.restore'), cancelButtonText: t('common:cancel'), type: 'warning' },
    );
  } catch { return; }
  await act('restore', () => syncApi.restoreNow(), { task: 'restore' });
  loadBackups();
}

async function typePassphrase() {
  if (await act('pass', () => syncApi.setPassphrase(form.pass))) {
    resetForm();
    ElMessage.success(t('settings:sync.passSaved'));
    act('sync', () => syncApi.now(), { task: 'now' });
  }
}

const changing = ref(false);
async function changePassphrase() {
  if (await act('change', () => syncApi.changePassphrase(form.current, form.next), { task: 'change', done: t('settings:sync.passChanged') })) {
    resetForm();
    changing.value = false;
  }
}

async function disconnect() {
  let deleteRemote = false;
  try {
    await confirmBox(
      t('settings:sync.disconnectConfirm'),
      t('common:disconnect'), {
        confirmButtonText: t('common:disconnect'), cancelButtonText: t('common:cancel'), type: 'warning',
        distinguishCancelAndClose: true,
      },
    );
  } catch { return; }
  try {
    await confirmBox(
      t('settings:sync.deleteRemoteConfirm', { provider: providerLabel.value }),
      t('settings:sync.deleteRemoteTitle'), { confirmButtonText: t('settings:sync.deleteRemote'), cancelButtonText: t('settings:sync.keepRemote'), type: 'warning', distinguishCancelAndClose: true },
    );
    deleteRemote = true;
  } catch (action) {
    if (action === 'close') return;
  }
  // Deleting the cloud backup is a round trip; forgetting the account is local.
  await act('disconnect', () => syncApi.disconnect(deleteRemote), deleteRemote ? { task: 'disconnect' } : {});
  remote.value = null;
}

/** Before the first sync: just pick another place (nothing to delete). */
async function changeProvider() {
  await act('disconnect', () => syncApi.disconnect(false));
  remote.value = null;
  resetForm();
}

const autoSync = computed({
  get: () => !!cfg.value?.auto,
  set: async (v) => { await syncApi.setAuto(v); await sync.refresh(); },
});

const backups = ref<LocalBackup[]>([]);
async function loadBackups() {
  try { backups.value = await syncApi.localBackups(); } catch { backups.value = []; }
}
async function restoreBackup(b: LocalBackup) {
  try {
    await confirmBox(
      t('settings:sync.restoreLocalConfirm', { date: fmtDate(b.updated_at) }),
      t('settings:sync.restoreLocalTitle'), { confirmButtonText: t('settings:sync.restore'), cancelButtonText: t('common:cancel'), type: 'warning' },
    );
  } catch { return; }
  if (await act('local', () => syncApi.restoreLocal(b.path), { task: 'local', done: t('settings:sync.localRestored') })) {
    if (alive) loadBackups();
  }
}

watch(visible, (v) => { if (v) { sync.refresh(); loadBackups(); } }, { immediate: true });

function fmtDate(iso: string | null | undefined) {
  if (!iso) return '';
  const d = new Date(iso);
  return isNaN(d.getTime()) ? iso : d.toLocaleString(locale(), { dateStyle: 'medium', timeStyle: 'short' });
}
function ago(iso: string | null | undefined) {
  if (!iso) return t('settings:sync.never');
  const s = Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000);
  if (s < 60) return t('settings:sync.justNow');
  if (s < 3600) return t('settings:sync.minutesAgo', { n: Math.round(s / 60) });
  if (s < 86400) return t('settings:sync.hoursAgo', { n: Math.round(s / 3600) });
  return fmtDate(iso);
}

const run = computed(() => info.value?.status ?? null);
const statusLine = computed(() => {
  if (!info.value) return null;
  if (run.value?.running) return { kind: 'busy', text: t('settings:sync.syncing') };
  if (run.value?.last_error) return { kind: 'error', text: tb(run.value.last_error) };
  if (info.value.dirty) return { kind: 'dirty', text: t(cfg.value?.auto ? 'settings:sync.dirtyAuto' : 'settings:sync.dirty') };
  return { kind: 'ok', text: t('settings:sync.synced', { ago: ago(info.value.last_sync_at) }) };
});
const needsPassphrase = computed(() => run.value?.last_error_kind === 'wrong_passphrase');
const needsSignIn = computed(() => run.value?.last_error_kind === 'sync_auth');

const PROVIDER_HINT: Record<ProviderKind, string> = {
  google_drive: 'settings:sync.hint.googleDrive',
  onedrive: 'settings:sync.hint.onedrive',
  folder: 'settings:sync.hint.folder',
};
</script>

<template>
  <el-dialog v-model="visible" :title="$t('settings:title')" width="860px" class="st-dialog" append-to-body destroy-on-close>
    <div class="st">
      <nav class="st-nav">
        <button :class="{ on: section === 'general' }" @click="section = 'general'"><el-icon><ei-setting /></el-icon>{{ $t('settings:nav.general') }}</button>
        <button :class="{ on: section === 'sync' }" @click="section = 'sync'"><el-icon><ei-upload-filled /></el-icon>{{ $t('settings:nav.sync') }}</button>
        <button :class="{ on: section === 'ai' }" @click="section = 'ai'"><el-icon><ei-memo /></el-icon>{{ $t('ai:contexts.settingsNav') }}</button>
        <button :class="{ on: section === 'mcp' }" @click="section = 'mcp'"><el-icon><ei-cpu /></el-icon>{{ $t('mcp:nav') }}</button>
        <button :class="{ on: section === 'devices' }" @click="section = 'devices'"><el-icon><ei-iphone /></el-icon>{{ $t('devices:nav') }}</button>
        <button :class="{ on: section === 'secrets' }" @click="section = 'secrets'"><el-icon><ei-key /></el-icon>{{ $t('secretAccounts:nav') }}</button>
        <button :class="{ on: section === 'sshProfiles' }" @click="section = 'sshProfiles'"><el-icon><ei-connection /></el-icon>{{ $t('tunnel:profiles.nav') }}</button>
        <button :class="{ on: section === 'lineageSources' }" @click="section = 'lineageSources'"><el-icon><ei-share /></el-icon>{{ $t('dependencies:sources.nav') }}</button>
        <button :class="{ on: section === 'lint' }" @click="section = 'lint'"><el-icon><ei-circle-check /></el-icon>{{ $t('lint:nav') }}</button>
        <button :class="{ on: section === 'format' }" @click="section = 'format'"><el-icon><ei-brush /></el-icon>{{ $t('format:nav') }}</button>
        <button :class="{ on: section === 'snippets' }" @click="section = 'snippets'"><el-icon><ei-document-copy /></el-icon>{{ $t('snippets:nav') }}</button>
        <button :class="{ on: section === 'shortcuts' }" @click="section = 'shortcuts'">
          <el-icon><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"><rect x="2.5" y="6" width="19" height="12" rx="2" /><path d="M6 10h.01M10 10h.01M14 10h.01M18 10h.01M7 14h10" /></svg></el-icon>{{ $t('shortcuts:nav') }}
        </button>
        <button :class="{ on: section === 'mail' }" @click="section = 'mail'"><el-icon><ei-message /></el-icon>{{ $t('mail:nav') }}</button>
        <button :class="{ on: section === 'maps' }" @click="section = 'maps'"><el-icon><ei-map-location /></el-icon>{{ $t('map:settings.nav') }}</button>
        <button :class="{ on: section === 'notebooks' }" @click="section = 'notebooks'"><el-icon><ei-notebook /></el-icon>{{ $t('notebook:settings.nav') }}</button>
        <button :class="{ on: section === 'logs' }" @click="section = 'logs'"><el-icon><ei-tickets /></el-icon>{{ $t('logs:nav') }}</button>
        <button v-if="driverPackages" :class="{ on: section === 'drivers' }" @click="section = 'drivers'"><el-icon><ei-connection /></el-icon>{{ $t('settings:nav.drivers') }}</button>
        <!-- Voluntary support: opens Buy Me a Coffee in the browser. -->
        <button class="st-support" :title="$t('settings:nav.supportHint')" @click="openSupport">
          <span class="st-heart">♥</span>{{ $t('settings:nav.support') }}
        </button>
      </nav>

      <!-- General -->
      <section v-if="section === 'general'" class="st-body">
        <h3>{{ $t('settings:nav.general') }}</h3>
        <p class="st-muted">{{ $t('settings:general.help') }}</p>
        <div class="st-row">
          <div><strong>{{ $t('common:language') }}</strong><span>{{ $t('common:languageHelp') }}</span></div>
          <el-select :model-value="language" style="width: 240px" @update:model-value="pickLanguage">
            <el-option v-for="l in LANGUAGES" :key="l.code" :label="l.name" :value="l.code" />
          </el-select>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.theme') }}</strong><span>{{ $t('settings:general.themeHelp') }}</span></div>
          <el-select v-model="theme" style="width: 240px; flex-shrink: 0">
            <el-option v-for="th in THEMES" :key="th" :label="$t(`settings:general.themes.${th}`)" :value="th" />
          </el-select>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.zoom') }}</strong><span>{{ $t('settings:general.zoomHelp', { mod: zoomMod }) }}</span></div>
          <div class="st-zoom">
            <el-button :aria-label="$t('settings:general.zoomOut')" :disabled="zoom <= ZOOM_LEVELS[0]" :title="$t('settings:general.zoomOut')" @click="zoomStep(-1)"><el-icon><ei-minus /></el-icon></el-button>
            <el-button class="st-zoom-pct" :title="$t('settings:general.zoomReset')" @click="zoomStep(0)">{{ zoomPct }}</el-button>
            <el-button :aria-label="$t('settings:general.zoomIn')" :disabled="zoom >= ZOOM_LEVELS[ZOOM_LEVELS.length - 1]" :title="$t('settings:general.zoomIn')" @click="zoomStep(1)"><el-icon><ei-plus /></el-icon></el-button>
          </div>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.editorFontSize') }}</strong><span>{{ $t('settings:general.editorFontSizeHelp') }}</span></div>
          <el-select v-model="editorFont" style="width: 240px">
            <el-option v-for="n in FONT_SIZES" :key="n" :label="`${n} px`" :value="n" />
          </el-select>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.gridFontSize') }}</strong><span>{{ $t('settings:general.gridFontSizeHelp') }}</span></div>
          <el-select v-model="gridFont" style="width: 240px">
            <el-option v-for="n in FONT_SIZES" :key="n" :label="`${n} px`" :value="n" />
          </el-select>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.gridTypes') }}</strong><span>{{ $t('settings:general.gridTypesHelp') }}</span></div>
          <el-switch v-model="gridTypes" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.copyFormat') }}</strong><span>{{ $t('settings:general.copyFormatHelp') }}</span></div>
          <el-select v-model="copyFormat" style="width: 240px">
            <el-option v-for="f in COPY_FORMATS" :key="f.id" :label="f.name" :value="f.id" />
          </el-select>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.maxRows') }}</strong><span>{{ $t('settings:general.maxRowsHelp') }}</span></div>
          <el-select v-model="maxRows" style="width: 240px">
            <el-option v-for="n in maxRowsOptions" :key="n" :label="n.toLocaleString(locale())" :value="n" />
            <el-option :label="$t('query:status.rowsAllOption')" :value="ALL_ROWS" />
          </el-select>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.viewerLimit') }}</strong><span>{{ $t('settings:general.viewerLimitHelp') }}</span></div>
          <el-input-number v-model="viewerLimit" :min="VIEWER_LIMIT_MIN" :max="VIEWER_LIMIT_MAX" :step="16" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.keptResults') }}</strong><span>{{ $t('settings:general.keptResultsHelp') }}</span></div>
          <el-select v-model="keptResults" style="width: 240px">
            <el-option v-for="n in keptOptions" :key="n" :label="n.toLocaleString(locale())" :value="n" />
          </el-select>
        </div>
        <div class="st-row">
          <div>
            <strong>{{ $t('settings:general.keepResults') }}</strong>
            <span>{{ $t('settings:general.keepResultsHelp') }}</span>
            <span v-if="resultsStatus?.reason === 'no_vault'" class="st-warn">{{ $t('settings:general.keepResultsNoVault') }}</span>
          </div>
          <el-switch v-model="keepOnClose" :disabled="resultsStatus?.reason === 'no_vault'" />
        </div>
        <div v-if="keepOnClose" class="st-row">
          <div>
            <strong>{{ $t('settings:general.resultsSpace') }}</strong>
            <span>{{ $t('settings:general.resultsSpaceHelp', { size: formatBytes(resultsStatus?.bytes ?? 0) }) }}</span>
          </div>
          <div class="st-inline">
            <el-select v-model="resultsSpaceValue" style="width: 140px">
              <el-option v-for="n in resultsSpaceOptions" :key="n" :label="formatBytes(n)" :value="n" />
            </el-select>
            <el-button :disabled="!resultsStatus?.bytes" @click="clearStoredResults()">{{ $t('settings:general.clearResults') }}</el-button>
          </div>
        </div>
        <DuckdbExtensionRepoSetting />
        <div class="st-row">
          <div><strong>{{ $t('settings:general.longQueryNotice') }}</strong><span>{{ $t('settings:general.longQueryNoticeHelp') }}</span></div>
          <div class="st-inline">
            <el-input-number v-model="longQuerySecs" :min="1" :max="86400" :step="5" />
            <el-switch v-model="longQueryNotice" />
          </div>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.vim') }}</strong><span>{{ $t('settings:general.vimHelp') }}</span></div>
          <el-switch v-model="vimMode" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.autoAlias') }}</strong><span>{{ $t('settings:general.autoAliasHelp') }}</span></div>
          <el-switch v-model="autoAlias" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.runLens') }}</strong><span>{{ $t('settings:general.runLensHelp') }}</span></div>
          <el-switch v-model="runLens" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.groupBySchema') }}</strong><span>{{ $t('settings:general.groupBySchemaHelp') }}</span></div>
          <el-switch v-model="groupBySchema" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.lineagePrecompute') }}</strong><span>{{ $t('settings:general.lineagePrecomputeHelp') }}</span></div>
          <div class="st-inline">
            <el-button @click="clearLineageCache()">{{ $t('settings:general.lineageCacheClear') }}</el-button>
            <el-switch v-model="lineagePrecompute" />
          </div>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.lineageModelTimeout') }}</strong><span>{{ $t('settings:general.lineageModelTimeoutHelp') }}</span></div>
          <el-input-number v-model="lineageModelTimeout" :min="10" :max="3600" :step="30" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.lineageScanParallel') }}</strong><span>{{ $t('settings:general.lineageScanParallelHelp') }}</span></div>
          <el-input-number v-model="lineageScanParallel" :min="1" :max="16" :step="1" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.lineageOpenTimeout') }}</strong><span>{{ $t('settings:general.lineageOpenTimeoutHelp') }}</span></div>
          <el-input-number v-model="lineageOpenTimeout" :min="10" :max="3600" :step="60" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.lineageSearchBudget') }}</strong><span>{{ $t('settings:general.lineageSearchBudgetHelp') }}</span></div>
          <el-input-number v-model="lineageSearchBudget" :min="10" :max="3600" :step="60" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.lineagePbiAdminScan') }}</strong><span>{{ $t('settings:general.lineagePbiAdminScanHelp') }}</span></div>
          <el-switch v-model="lineagePbiAdminScan" />
        </div>
        <div v-for="c in powerBiConnections" :key="c.id" class="st-row">
          <div><strong>{{ $t('settings:general.lineagePbiAdminConnection', { name: c.name }) }}</strong></div>
          <el-button :loading="authorizing === c.id" :disabled="!lineagePbiAdminScan" @click="authorizePbiAdmin(c.id)">{{ $t('settings:general.lineagePbiAdminAuthorize') }}</el-button>
        </div>
        <div class="st-row">
          <div><strong>{{ $t('settings:general.dockerDetect') }}</strong><span>{{ $t('settings:general.dockerDetectHelp') }}</span></div>
          <el-switch v-model="dockerDetect" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('updates:settings.installId') }}</strong><span>{{ $t('updates:settings.installIdHelp') }}</span></div>
          <el-switch v-model="sendInstallId" />
        </div>
        <div class="st-row">
          <div><strong>{{ $t('updates:settings.installed', { version: appVersion || '…' }) }}</strong><span>{{ $t('updates:settings.help') }}</span></div>
          <el-button :loading="checkingForUpdate" @click="checkForUpdateNow">{{ $t('updates:settings.check') }}</el-button>
        </div>
        <CliCommandSetting />
      </section>

      <!-- The AI: models and providers, approvals, instructions (docs/ai-assistant.md) -->
      <section v-else-if="section === 'ai'" class="st-body">
        <h3>{{ $t('ai:contexts.settingsNav') }}</h3>
        <AiProvidersSettings />
        <AiApprovalSetting />
        <p class="st-ai-note">{{ $t('ai:contexts.globalHelp') }}</p>
        <el-input
          :model-value="globalInstructions"
          type="textarea"
          :rows="12"
          :placeholder="$t('ai:contexts.globalPlaceholder')"
          @update:model-value="onGlobalInstructions"
          @blur="saveGlobalInstructions"
        />
        <p class="st-ai-note">{{ $t('ai:contexts.guidance') }}</p>
        <p class="st-ai-note">{{ $t('ai:contexts.sharing') }}</p>
      </section>

      <!-- The local MCP server (docs/mcp.md) -->
      <section v-else-if="section === 'mcp'" class="st-body">
        <McpSettings />
      </section>

      <!-- The phone app (docs/mobile-companion.md) -->
      <section v-else-if="section === 'devices'" class="st-body">
        <DevicesSettings />
      </section>

      <!-- Secret-manager accounts of this computer (docs/secret-sources.md) -->
      <section v-else-if="section === 'secrets'" class="st-body">
        <SecretAccountsSettings />
      </section>

      <!-- SSH tunnel profiles (docs/ssh-tunnels.md, "Profiles") -->
      <section v-else-if="section === 'sshProfiles'" class="st-body">
        <SshProfilesSettings />
      </section>

      <!-- The lineage's internal connections (components/LineageSourcesSettings.vue) -->
      <section v-else-if="section === 'lineageSources'" class="st-body">
        <LineageSourcesSettings />
      </section>

      <!-- The mail server of the scheduled tasks -->
      <section v-else-if="section === 'mail'" class="st-body">
        <MailSettings />
      </section>

      <!-- The results' map view: base map and online tiles (composables/mapTiles.ts) -->
      <section v-else-if="section === 'maps'" class="st-body">
        <MapSettings />
      </section>

      <!-- Notebooks: how much of each result the file keeps (docs/notebooks.md) -->
      <section v-else-if="section === 'notebooks'" class="st-body">
        <NotebookSettings />
      </section>

      <!-- DBine's own logs, for support (docs/troubleshooting.md) -->
      <section v-else-if="section === 'logs'" class="st-body">
        <LogSettings />
      </section>

      <!-- The query editor's linter -->
      <section v-else-if="section === 'lint'" class="st-body">
        <LintSettings />
      </section>

      <!-- The query editor's formatter profiles -->
      <section v-else-if="section === 'format'" class="st-body">
        <FormatSettings />
      </section>

      <!-- Keyboard shortcuts (composables/commands.ts) -->
      <section v-else-if="section === 'shortcuts'" class="st-body">
        <ShortcutSettings />
      </section>

      <!-- The query editor's snippets -->
      <section v-else-if="section === 'snippets'" class="st-body">
        <SnippetSettings />
      </section>

      <!-- Downloadable drivers -->
      <section v-else-if="section === 'drivers' && driverPackages" class="st-body">
        <h3>{{ $t('settings:nav.drivers') }}</h3>
        <DriversSettings :packages="driverPackages" @changed="loadDrivers" />
      </section>

      <!-- Sync -->
      <section v-else class="st-body">
        <h3>{{ $t('settings:sync.heading') }}</h3>
        <p class="st-muted">{{ $t('settings:sync.intro') }}</p>

        <div v-if="cfg?.enabled" class="st-secure-line">
          <el-icon><ei-lock /></el-icon>
          {{ $t('settings:sync.secureLine') }}
        </div>
        <div v-else class="st-secure">
          <el-icon :size="22" class="st-secure-icon"><ei-lock /></el-icon>
          <div>
            <strong>{{ $t('settings:sync.secureTitle') }}</strong>
            <p>
              {{ $t('settings:sync.secureBody') }}
              <b>{{ $t('settings:sync.secureWarning') }}</b>
            </p>
          </div>
        </div>

        <!-- 1. Where -->
        <template v-if="!cfg?.provider">
          <h4>{{ $t('settings:sync.where') }}</h4>
          <div class="st-providers">
            <button
              v-for="p in info?.providers ?? []"
              :key="p.kind"
              class="st-provider"
              :disabled="!p.available || !!connecting"
              @click="connect(p.kind)"
            >
              <span class="st-plogo" :class="p.kind">
                <el-icon v-if="p.kind === 'folder'" :size="20"><ei-folder /></el-icon>
                <template v-else>{{ p.kind === 'google_drive' ? 'G' : 'O' }}</template>
              </span>
              <strong>{{ tb(p.label) }}</strong>
              <span class="st-phint">{{ p.available ? $t(PROVIDER_HINT[p.kind]) : $t('settings:sync.notAvailable') }}</span>
              <span v-if="connecting === p.kind" class="st-pbusy"><el-icon class="is-loading"><ei-loading /></el-icon> {{ p.kind === 'folder' ? $t('settings:sync.checking') : $t('settings:sync.signInBrowser') }}</span>
            </button>
          </div>
          <el-button v-if="connecting && connecting !== 'folder'" style="margin-top: 10px" @click="cancelConnect">{{ $t('common:cancel') }}</el-button>
        </template>

        <!-- 2. First upload or restore -->
        <template v-else-if="pendingSetup">
          <div class="st-account">
            <span class="st-plogo" :class="cfg.provider">
              <el-icon v-if="cfg.provider === 'folder'" :size="18"><ei-folder /></el-icon>
              <template v-else>{{ cfg.provider === 'google_drive' ? 'G' : 'O' }}</template>
            </span>
            <div><strong>{{ providerLabel }}</strong><span>{{ cfg.account }}</span></div>
            <el-button text size="small" @click="changeProvider">{{ $t('settings:sync.change') }}</el-button>
          </div>

          <template v-if="remote && !form.replace">
            <h4>{{ $t('settings:sync.foundBackup') }}</h4>
            <p class="st-muted">
              <i18next :translation="$t('settings:sync.foundBackupBody', { date: fmtDate(remote.updated_at) })">
                <template #device><b>{{ remote.device }}</b></template>
              </i18next>
            </p>
            <el-input v-model="form.pass" type="password" show-password :placeholder="$t('settings:sync.backupPassphrase')" style="max-width: 420px" @keyup.enter="form.pass && setupRestore()" />
            <div class="st-actions">
              <el-button type="primary" :disabled="!form.pass" :loading="busy === 'setup'" @click="setupRestore">{{ $t('settings:sync.restoreHere') }}</el-button>
              <el-button text @click="form.replace = true; form.pass = ''">{{ $t('settings:sync.replaceWithThis') }}</el-button>
            </div>
          </template>

          <template v-else>
            <h4>{{ remote ? $t('settings:sync.replaceHeading') : $t('settings:sync.choosePassphrase') }}</h4>
            <p class="st-muted">{{ $t('settings:sync.passphraseHelp') }}</p>
            <div class="st-pass">
              <el-input v-model="form.pass" type="password" show-password :placeholder="$t('settings:sync.passphrase')" />
              <div class="st-meter"><div :style="{ width: strength(form.pass).pct + '%', background: strength(form.pass).color }" /></div>
              <span class="st-meter-label">{{ form.pass ? strength(form.pass).label : $t('settings:sync.strength.min', { min: MIN }) }}</span>
              <el-input v-model="form.confirm" type="password" show-password :placeholder="$t('settings:sync.repeat')" style="margin-top: 8px" />
              <span v-if="form.confirm && form.confirm !== form.pass" class="st-err">{{ $t('settings:sync.mismatch') }}</span>
              <el-checkbox v-model="form.understood" style="margin-top: 8px">
                {{ $t('settings:sync.understood') }}
              </el-checkbox>
            </div>
            <div class="st-actions">
              <el-button type="primary" :disabled="!newOk" :loading="busy === 'setup'" @click="setupUpload">
                {{ remote ? $t('settings:sync.replaceAndEnable') : $t('settings:sync.enableAndUpload') }}
              </el-button>
              <el-button v-if="remote" text @click="form.replace = false; form.pass = ''; form.confirm = ''">{{ $t('settings:sync.goBack') }}</el-button>
            </div>
          </template>
        </template>

        <!-- 3. Active -->
        <template v-else-if="cfg">
          <div class="st-account">
            <span class="st-plogo" :class="cfg.provider">
              <el-icon v-if="cfg.provider === 'folder'" :size="18"><ei-folder /></el-icon>
              <template v-else>{{ cfg.provider === 'google_drive' ? 'G' : 'O' }}</template>
            </span>
            <div><strong>{{ providerLabel }}</strong><span>{{ cfg.account }}</span></div>
            <span v-if="statusLine" class="st-status" :class="statusLine.kind">
              <el-icon v-if="statusLine.kind === 'busy'" class="is-loading"><ei-loading /></el-icon>
              <el-icon v-else-if="statusLine.kind === 'error'"><ei-warning-filled /></el-icon>
              <el-icon v-else-if="statusLine.kind === 'ok'"><ei-circle-check-filled /></el-icon>
              <el-icon v-else><ei-upload /></el-icon>
              {{ statusLine.text }}
            </span>
          </div>

          <div v-if="needsPassphrase" class="st-callout">
            <p>{{ $t('settings:sync.wrongPassphrase') }}</p>
            <div class="st-inline">
              <el-input v-model="form.pass" type="password" show-password :placeholder="$t('settings:sync.currentBackupPassphrase')" @keyup.enter="form.pass && typePassphrase()" />
              <el-button type="primary" :disabled="!form.pass" :loading="busy === 'pass'" @click="typePassphrase">{{ $t('common:save') }}</el-button>
            </div>
          </div>
          <div v-if="needsSignIn" class="st-callout">
            <p>{{ $t('settings:sync.signInAgain', { provider: providerLabel }) }}</p>
            <el-button type="primary" :loading="connecting === cfg.provider" @click="connect(cfg.provider!)">{{ $t('settings:sync.reconnect') }}</el-button>
          </div>

          <div class="st-row">
            <div><strong>{{ $t('settings:sync.auto') }}</strong><span>{{ $t('settings:sync.autoHelp') }}</span></div>
            <el-switch v-model="autoSync" />
          </div>

          <div class="st-actions">
            <el-button :loading="busy === 'sync'" @click="act('sync', () => syncApi.now(), { task: 'now' })"><el-icon><ei-refresh /></el-icon>&nbsp;{{ $t('settings:sync.syncNow') }}</el-button>
            <el-button :loading="busy === 'upload'" @click="act('upload', () => syncApi.uploadNow(), { task: 'upload' })"><el-icon><ei-upload /></el-icon>&nbsp;{{ $t('settings:sync.uploadNow') }}</el-button>
            <el-button :loading="busy === 'restore'" @click="restoreNow"><el-icon><ei-download /></el-icon>&nbsp;{{ $t('settings:sync.restoreFromCloud') }}</el-button>
          </div>

          <h4>{{ $t('settings:sync.passphrase') }}</h4>
          <el-button v-if="!changing" @click="changing = true">{{ $t('settings:sync.changePassphrase') }}</el-button>
          <div v-else class="st-pass">
            <el-input v-model="form.current" type="password" show-password :placeholder="$t('settings:sync.currentPassphrase')" />
            <el-input v-model="form.next" type="password" show-password :placeholder="$t('settings:sync.newPassphrase')" style="margin-top: 8px" />
            <div class="st-meter"><div :style="{ width: strength(form.next).pct + '%', background: strength(form.next).color }" /></div>
            <span class="st-meter-label">{{ form.next ? strength(form.next).label : $t('settings:sync.strength.min', { min: MIN }) }}</span>
            <el-input v-model="form.nextConfirm" type="password" show-password :placeholder="$t('settings:sync.repeatNew')" style="margin-top: 8px" />
            <div class="st-actions">
              <el-button
                type="primary"
                :disabled="!form.current || form.next.length < MIN || form.next !== form.nextConfirm"
                :loading="busy === 'change'"
                @click="changePassphrase"
              >{{ $t('settings:sync.changeAndReencrypt') }}</el-button>
              <el-button text @click="changing = false; resetForm()">{{ $t('common:cancel') }}</el-button>
            </div>
          </div>

          <h4>{{ $t('settings:sync.localCopies') }}</h4>
          <p class="st-muted st-small">{{ $t('settings:sync.localCopiesHelp') }}</p>
          <div v-if="!backups.length" class="st-muted st-small">{{ $t('settings:sync.noneYet') }}</div>
          <div v-for="b in backups" :key="b.path" class="st-backup">
            <span>{{ fmtDate(b.updated_at) }}</span>
            <span class="st-muted">{{ b.device }} · {{ (b.size / 1024).toFixed(0) }} KB</span>
            <el-button size="small" text :loading="busy === 'local'" @click="restoreBackup(b)">{{ $t('settings:sync.restore') }}</el-button>
          </div>

          <h4>{{ $t('common:disconnect') }}</h4>
          <el-button type="danger" plain :loading="busy === 'disconnect'" @click="disconnect">{{ $t('settings:sync.stopSyncing') }}</el-button>
        </template>
      </section>
    </div>
    <template v-if="busy && task" #footer>
      <el-button @click="toBackground">{{ $t('tasks:panel.background') }}</el-button>
    </template>
  </el-dialog>
</template>

<style scoped>
.st-row > .st-zoom { flex-direction: row; flex-shrink: 0; gap: 4px; width: 240px; }
.st-zoom .el-button + .el-button { margin-left: 0; }
.st-zoom-pct { flex: 1; font-variant-numeric: tabular-nums; }
/* A row's group of controls stays on one line and keeps its size: the text column wraps instead. */
.st-row > .st-inline { flex-direction: row; align-items: center; flex-shrink: 0; }
.st { display: flex; min-height: 480px; max-height: 70vh; margin: -10px -20px -20px; }
.st-nav { width: 180px; flex: none; padding: 10px 8px; border-right: 1px solid var(--nm-border); display: flex; flex-direction: column; gap: 2px; }
.st-nav button {
  display: flex; align-items: center; gap: 8px; padding: 7px 10px; border: none; border-radius: 4px; background: transparent;
  color: var(--nm-text-dim); font: inherit; font-size: 13px; text-align: left; cursor: pointer;
}
.st-nav button:hover { background: var(--ide-hover); color: var(--nm-text-strong); }
.st-nav button.on { background: var(--ide-selection); color: var(--nm-text-strong); }
.st-nav .st-support { margin-top: auto; }
.st-heart { width: 16px; text-align: center; color: var(--nm-danger); }
.st-body { flex: 1; min-width: 0; overflow: hidden auto; padding: 14px 22px 22px; }
.st-body h3 { margin: 0 0 4px; font-size: 16px; color: var(--nm-text-strong); }
.st-body h4 { margin: 20px 0 8px; font-size: 13px; color: var(--nm-text-strong); }
.st-muted { color: var(--nm-text-dim); font-size: 12.5px; line-height: 1.5; margin: 0 0 10px; }
.st-small { font-size: 12px; }
.st-ai-note { margin: 8px 0; font-size: 12px; color: var(--nm-text-dim); }
.st-row { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 12px 0; border-bottom: 1px solid var(--nm-border); }
.st-row > div { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
/* The number fields keep their width: with a long label (Portuguese, German) the rule above shrank them until the digits were cut. */
.st-row > .el-input-number { display: inline-flex; flex-direction: row; flex: 0 0 auto; width: 150px; gap: 0; }
.st-row strong { font-size: 13px; color: var(--nm-text-strong); font-weight: 500; }
.st-row span { font-size: 12px; color: var(--nm-text-dim); }
.st-row span.st-warn { display: block; margin-top: 4px; color: var(--nm-warn-fg); }

.st-secure {
  display: flex; gap: 12px; padding: 12px 14px; margin: 6px 0 4px; border-radius: 6px;
  background: color-mix(in srgb, var(--nm-success) 9%, transparent); border: 1px solid color-mix(in srgb, var(--nm-success) 35%, transparent);
}
.st-secure-line { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--nm-success); margin: 2px 0 4px; }
.st-account .st-plogo { color: #fff; }
.st-secure-icon { color: var(--nm-success); flex: none; margin-top: 2px; }
.st-secure strong { font-size: 13px; color: var(--nm-text-strong); }
.st-secure p { margin: 4px 0 0; font-size: 12.5px; line-height: 1.55; color: var(--nm-text); }

.st-providers { display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; }
.st-provider {
  display: flex; flex-direction: column; align-items: flex-start; gap: 6px; padding: 12px; border-radius: 6px; text-align: left;
  border: 1px solid var(--nm-border); background: var(--ide-panel, transparent); color: var(--nm-text); font: inherit; cursor: pointer;
}
.st-provider:hover:not(:disabled) { border-color: var(--el-color-primary); }
.st-provider:disabled { opacity: 0.55; cursor: not-allowed; }
.st-provider strong { font-size: 13px; color: var(--nm-text-strong); }
.st-phint { font-size: 11.5px; color: var(--nm-text-dim); line-height: 1.45; }
.st-pbusy { font-size: 12px; color: var(--el-color-primary); display: flex; align-items: center; gap: 6px; }
.st-plogo {
  display: inline-flex; align-items: center; justify-content: center; width: 30px; height: 30px; border-radius: 6px; flex: none;
  font-weight: 700; font-size: 15px; color: #fff; background: #5f6368;
}
.st-plogo.google_drive { background: #1a73e8; }
.st-plogo.onedrive { background: #0364b8; }

.st-account { display: flex; align-items: center; gap: 10px; padding: 10px 12px; margin-top: 12px; border: 1px solid var(--nm-border); border-radius: 6px; }
.st-account > div { display: flex; flex-direction: column; min-width: 0; flex: 1; }
.st-account strong { font-size: 13px; color: var(--nm-text-strong); }
.st-account span { font-size: 12px; color: var(--nm-text-dim); overflow: hidden; text-overflow: ellipsis; }
.st-status { display: flex; align-items: center; gap: 5px; font-size: 12px; max-width: 45%; text-align: right; }
.st-status.ok { color: var(--nm-success); }
.st-status.error { color: var(--nm-danger); }
.st-status.dirty, .st-status.busy { color: var(--nm-text-dim); }

.st-callout { margin-top: 10px; padding: 10px 12px; border-radius: 6px; border: 1px solid color-mix(in srgb, var(--nm-warning) 45%, transparent); background: color-mix(in srgb, var(--nm-warning) 8%, transparent); }
.st-callout p { margin: 0 0 8px; font-size: 12.5px; }
.st-inline { display: flex; gap: 8px; max-width: 480px; }
.st-actions { display: flex; flex-wrap: wrap; gap: 8px; margin: 12px 0 8px; }
.st-actions :deep(.el-button + .el-button) { margin-left: 0; }
.st-pass { display: flex; flex-direction: column; max-width: 420px; }
.st-meter { height: 3px; margin-top: 6px; border-radius: 2px; background: var(--nm-border); overflow: hidden; }
.st-meter > div { height: 100%; transition: width 0.2s; }
.st-meter-label { font-size: 11.5px; color: var(--nm-text-dim); margin-top: 3px; }
.st-err { font-size: 12px; color: var(--nm-danger); margin-top: 3px; }
.st-backup { display: flex; align-items: center; gap: 12px; padding: 4px 0; font-size: 12.5px; }
.st-backup .st-muted { margin: 0; flex: 1; }
</style>
