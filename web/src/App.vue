<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { ELEMENT_LOCALES } from './i18n/element';
import { SETTING_KEY, isLang, language, setLanguage, t } from './i18n';
import { ElMessage } from 'element-plus';
import FolderDialog from './components/FolderDialog.vue';
import MoveDialog from './components/MoveDialog.vue';
import DatabaseDialogs from './components/DatabaseDialogs.vue';
import SettingsDialog from './components/SettingsDialog.vue';
import McpApprovals from './components/McpApprovals.vue';
import AiSidebar from './components/AiSidebar.vue';
import EditorArea from './components/EditorArea.vue';
import ExplorerSidebar from './components/ExplorerSidebar.vue';
import LibrarySidebar from './components/LibrarySidebar.vue';
import HistorySidebar from './components/HistorySidebar.vue';
import FindInFilesSidebar from './components/FindInFilesSidebar.vue';
import ScheduledSidebar from './components/ScheduledSidebar.vue';
import ProjectsSidebar from './components/ProjectsSidebar.vue';
import ProjectDialogs from './components/ProjectDialogs.vue';
import LibraryDialogs from './components/LibraryDialogs.vue';
import OutputPanel from './components/OutputPanel.vue';
import StatusBar from './components/StatusBar.vue';
import FeedbackDialog from './components/FeedbackDialog.vue';
import FileDropOverlay from './components/FileDropOverlay.vue';
import { errorMessage } from './api/client';
import { newQuery } from './composables/actions';
import { pickAndOpen } from './composables/openFiles';
import { ownsShortcut, useAppMenu } from './composables/appMenu';
import { VIM_SETTING, commandForEvent, recordingKeys, registerCommand, runCommand } from './composables/commands';
import { useCrossWindow } from './composables/crossWindow';
import { useWorkbenchCommands } from './composables/workbenchCommands';
import { useProjectWatch } from './composables/projectWatch';
import { reopenClosedTab } from './composables/reopenTab';
import { fileDocs } from './composables/tabDocument';
import { useProjectsStore } from './stores/projects';
import { useServerJobsStore } from './stores/serverJobs';
import { useConnectionsStore } from './stores/connections';
import { useSettingsStore } from './stores/settings';
import { readJson, writeJson } from './stores/storage';
import { useSyncStore } from './stores/sync';
import { useTabsStore } from './stores/tabs';
import { useUiStore, type SidebarView } from './stores/ui';
import ObjectView from './views/ObjectView.vue';
import QueryView from './views/QueryView.vue';
import FileDiffView from './views/FileDiffView.vue';
import NotebookView from './views/NotebookView.vue';
import DesignerTabView from './views/DesignerTabView.vue';
import DiagramTabView from './views/DiagramTabView.vue';
import QueryBuilderView from './views/QueryBuilderView.vue';
import MigrationView from './views/MigrationView.vue';
import ContextView from './views/ContextView.vue';
import CompareView from './views/CompareView.vue';
import DataCompareView from './views/DataCompareView.vue';
import ConfigCompareView from './views/ConfigCompareView.vue';
import SecurityView from './views/SecurityView.vue';
import BackupsView from './views/BackupsView.vue';
import IndexUsageView from './views/IndexUsageView.vue';
import DependenciesView from './views/DependenciesView.vue';
import SearchView from './views/SearchView.vue';
import HealthView from './views/HealthView.vue';
import OptimizerView from './views/OptimizerView.vue';
import SubsetView from './views/SubsetView.vue';
import ScheduledTaskView from './views/ScheduledTaskView.vue';
import ServerJobView from './views/ServerJobView.vue';
import SchedulerObjectView from './views/SchedulerObjectView.vue';
import SchedulerLogView from './views/SchedulerLogView.vue';
import SparklesIcon from './components/SparklesIcon.vue';
import ConnectionView from './views/ConnectionView.vue';
import MonitorView from './views/MonitorView.vue';
import ProfilerView from './views/ProfilerView.vue';
import WelcomeView from './views/WelcomeView.vue';

// VS Code-like workbench: activity bar · explorer ·
// editor tabs + editor · bottom panel (output) · status bar. Every open tab
// stays mounted (hidden when inactive) so its editor, results and scroll
// survive switching tabs. Sizes are remembered per viewer.

const conns = useConnectionsStore();
const tabs = useTabsStore();
const ui = useUiStore();
// Revealing something in the explorer needs the explorer visible.
watch(() => ui.reveal?.seq, () => { sidebarOpen.value = true; ui.sidebarView = 'explorer'; });
// "Mostrar en Proyectos" (Explorer, tabs, the editor): the Proyectos sidebar.
const projects = useProjectsStore();
const serverJobs = useServerJobsStore();
watch(() => projects.focus?.seq, () => { sidebarOpen.value = true; ui.sidebarView = 'projects'; });
watch(() => serverJobs.focus?.seq, () => { sidebarOpen.value = true; ui.sidebarView = 'scheduled'; });

const sync = useSyncStore();
// Other windows' writes to the local state: reload what this one shows.
useCrossWindow();
// Project files changed on disk (here, another window, another editor).
useProjectWatch();

onMounted(async () => {
  try {
    await Promise.all([conns.load(), useSettingsStore().load()]);
    sync.init();
  } catch (e) {
    ElMessage.error(t('workbench:app.loadFailed', { error: errorMessage(e) }));
    return;
  }
  // Tabs of connections deleted since last run (a project's file stays, without a base).
  const ids = new Set(conns.list.map((c) => c.id));
  tabs.forgetConnections(new Set(tabs.tabs.filter((t) => t.kind !== 'connection' && t.connectionId && !ids.has(t.connectionId)).map((t) => t.connectionId)));
  tabs.closeWhere((t) => t.kind !== 'connection' && t.kind !== 'file' && t.kind !== 'fileDiff' && t.kind !== 'notebook' && !ids.has(t.connectionId));
  // Projects: file tabs follow their project's active base; a project
  // unlinked meanwhile leaves its tabs with saving off.
  projects.load().then(() => {
    for (const id of new Set(tabs.tabs.flatMap((t) => (t.kind === 'file' ? [t.projectId] : [])))) {
      if (projects.byId(id)) tabs.retargetProject(id, projects.activeTarget(id).target);
    }
    for (const d of fileDocs.values()) d.projectGone(!projects.byId(d.projectId()));
    tabs.closeWhere((t) => t.kind === 'fileDiff' && !projects.byId(t.projectId));
  });
  // Titles of reopened query tabs come from their database's query list.
  for (const t of tabs.tabs) if (t.kind === 'query') conns.loadQueries(t.connectionId, t.database);
});

const sidebarWidth = ref(readJson('dbine.sidebarWidth', 300));
const sidebarOpen = ref(readJson('dbine.sidebarOpen', true));
const panelHeight = ref(readJson('dbine.panelHeight', 180));
const panelOpen = ref(readJson('dbine.panelOpen', false));
/** "Enviar comentarios" (bottom of the activity bar). */
const feedbackOpen = ref(false);
watch(sidebarOpen, (v) => writeJson('dbine.sidebarOpen', v));
// The left sidebar shows the Explorer, Proyectos, the script Library (⭐) or the history.
ui.sidebarView = readJson<SidebarView>('dbine.sidebarView', 'explorer');
watch(() => ui.sidebarView, (v) => writeJson('dbine.sidebarView', v));
function toggleView(v: SidebarView) {
  if (sidebarOpen.value && ui.sidebarView === v) sidebarOpen.value = false;
  else { ui.sidebarView = v; sidebarOpen.value = true; }
}
watch(panelOpen, (v) => writeJson('dbine.panelOpen', v));
// AI assistant (right sidebar, ⌘I): open state and width per viewer.
ui.aiOpen = readJson('dbine.aiOpen', false);
const aiWidth = ref(readJson('dbine.aiWidth', 380));
watch(() => ui.aiOpen, (v) => writeJson('dbine.aiOpen', v));
function dragAi(e: PointerEvent) {
  const start = e.clientX;
  const from = aiWidth.value;
  const move = (ev: PointerEvent) => { aiWidth.value = Math.min(760, Math.max(280, from - (ev.clientX - start))); };
  const up = () => {
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
    writeJson('dbine.aiWidth', aiWidth.value);
  };
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
}

function drag(e: PointerEvent, axis: 'x' | 'y') {
  const start = axis === 'x' ? e.clientX : e.clientY;
  const from = axis === 'x' ? sidebarWidth.value : panelHeight.value;
  const move = (ev: PointerEvent) => {
    if (axis === 'x') sidebarWidth.value = Math.min(640, Math.max(200, from + ev.clientX - start));
    else panelHeight.value = Math.min(window.innerHeight - 200, Math.max(80, from - (ev.clientY - start)));
  };
  const up = () => {
    window.removeEventListener('pointermove', move);
    window.removeEventListener('pointerup', up);
    writeJson(axis === 'x' ? 'dbine.sidebarWidth' : 'dbine.panelHeight', axis === 'x' ? sidebarWidth.value : panelHeight.value);
  };
  window.addEventListener('pointermove', move);
  window.addEventListener('pointerup', up);
}

/** New query where the active tab is. */
function newQueryHere() {
  // The active tab's connection; when it has none saved ("Nueva conexión",
  // Configuración…), the last open tab that has one.
  const saved = (x: { connectionId: string } | null | undefined) => !!x?.connectionId && !!conns.byId(x.connectionId);
  const tab = saved(tabs.active) ? tabs.active : [...tabs.tabs].reverse().find(saved);
  if (!tab) { ElMessage.info(t('workbench:app.pickDatabase')); return; }
  newQuery(tab.connectionId, tab.database);
}

// The window's actions (composables/commands.ts): ⌘B explorer, ⌘J panel,
// ⌘W close tab, ⌘N new query (as in VS Code)… with the keys the user set.
const unregister = [
  registerCommand('view.explorer', () => { sidebarOpen.value = !sidebarOpen.value; }),
  registerCommand('view.output', () => { panelOpen.value = !panelOpen.value; }),
  registerCommand('file.closeTab', () => { if (tabs.activeId) tabs.close(tabs.activeId); }, () => !!tabs.activeId),
  registerCommand('file.reopenClosedTab', () => { void reopenClosedTab(); }, () => tabs.recentlyClosed.length > 0),
  registerCommand('file.newQuery', newQueryHere),
  registerCommand('app.settings', () => ui.openSettings()),
  registerCommand('view.ai', () => { ui.aiOpen = !ui.aiOpen; }),
  registerCommand('file.open', () => { void pickAndOpen(); }),
  registerCommand('editor.toggleVim', () => { settingsStore.set(VIM_SETTING, !settingsStore.get(VIM_SETTING, false)); }),
];
function onKey(e: KeyboardEvent) {
  if (recordingKeys.value || ownsShortcut(e)) return;
  const id = commandForEvent(e, 'global');
  if (id && runCommand(id)) e.preventDefault();
}
onMounted(() => window.addEventListener('keydown', onKey));
onBeforeUnmount(() => {
  window.removeEventListener('keydown', onKey);
  unregister.forEach((f) => f());
});
// The command palette (⌘⇧P) and "Ir a…" (⌘P): defined before the menu is
// built, so their items carry their keys.
useWorkbenchCommands({ showView: (v) => { ui.sidebarView = v; sidebarOpen.value = true; }, feedback: () => { feedbackOpen.value = true; } });
// macOS menu bar; it runs the shortcuts above while it's there.
useAppMenu({ newQuery: newQueryHere, toggleExplorer: () => { sidebarOpen.value = !sidebarOpen.value; }, toggleOutput: () => { panelOpen.value = !panelOpen.value; } });

// Element Plus's own texts (date pickers, "no data"…) in the app's language;
// the synced preference wins over this machine's once settings load.
const settingsStore = useSettingsStore();
const elLocale = computed(() => ELEMENT_LOCALES[language.value]);
watch(
  () => settingsStore.get<string | null>(SETTING_KEY, null),
  (lang) => { if (isLang(lang)) setLanguage(lang); },
);
</script>

<template>
  <el-config-provider :locale="elLocale">
  <div class="ide">
    <div class="ide-main" :style="{ gridTemplateColumns: `48px ${sidebarOpen ? sidebarWidth + 'px' : '0px'} 1fr ${ui.aiOpen ? aiWidth + 'px' : ''}` }">
      <nav class="ide-activity" :aria-label="$t('workbench:app.activityBar')">
        <div class="ide-activity-logo" title="DBine">
          <img src="/dbine.png" alt="DBine" width="26" height="26" />
        </div>
        <button class="ide-activity-item" :class="{ active: sidebarOpen && ui.sidebarView === 'explorer' }" :title="$t('workbench:app.explorer')" :aria-label="$t('workbench:app.explorer')" @click="toggleView('explorer')">
          <el-icon :size="22"><ei-coin /></el-icon>
        </button>
        <button class="ide-activity-item" :class="{ active: sidebarOpen && ui.sidebarView === 'projects' }" :title="$t('workbench:app.projects')" :aria-label="$t('workbench:app.projects')" @click="toggleView('projects')">
          <el-icon :size="21"><ei-folder-opened /></el-icon>
          <span v-if="projects.totalChanges" class="ide-activity-badge" :aria-label="$t('workbench:app.projectChanges', { count: projects.totalChanges })">{{ projects.totalChanges > 99 ? '99+' : projects.totalChanges }}</span>
        </button>
        <button class="ide-activity-item" :class="{ active: sidebarOpen && ui.sidebarView === 'library' }" :title="$t('workbench:app.library')" :aria-label="$t('workbench:app.library')" @click="toggleView('library')">
          <el-icon :size="21"><ei-star /></el-icon>
        </button>
        <button class="ide-activity-item" :class="{ active: sidebarOpen && ui.sidebarView === 'search' }" :title="$t('workbench:app.findInFiles')" :aria-label="$t('workbench:app.findInFiles')" @click="toggleView('search')">
          <el-icon :size="21"><ei-search /></el-icon>
        </button>
        <button class="ide-activity-item" :class="{ active: sidebarOpen && ui.sidebarView === 'history' }" :title="$t('history:title')" :aria-label="$t('history:title')" @click="toggleView('history')">
          <el-icon :size="21"><ei-clock /></el-icon>
        </button>
        <button class="ide-activity-item" :class="{ active: sidebarOpen && ui.sidebarView === 'scheduled' }" :title="$t('scheduled:title')" :aria-label="$t('scheduled:title')" @click="toggleView('scheduled')">
          <el-icon :size="21"><ei-alarm-clock /></el-icon>
        </button>
        <button class="ide-activity-item" :title="$t('workbench:app.newQuery')" :aria-label="$t('workbench:app.newQuery')" @click="newQueryHere">
          <el-icon :size="22"><ei-document-add /></el-icon>
        </button>
        <div style="flex: 1;" />
        <button class="ide-activity-item" :class="{ active: panelOpen }" :title="$t('workbench:app.output')" :aria-label="$t('workbench:app.output')" @click="panelOpen = !panelOpen">
          <el-icon :size="20"><ei-tickets /></el-icon>
        </button>
        <button class="ide-activity-item" :class="{ active: ui.aiOpen }" :title="$t('workbench:app.ai')" :aria-label="$t('workbench:app.ai')" @click="ui.aiOpen = !ui.aiOpen">
          <el-icon :size="21"><SparklesIcon /></el-icon>
        </button>
        <button class="ide-activity-item" :class="{ active: ui.settingsSection }" :title="$t('workbench:app.settings')" :aria-label="$t('workbench:app.settings')" @click="ui.openSettings()">
          <el-icon :size="21"><ei-setting /></el-icon>
        </button>
        <!-- Not a tool: last, smaller and dimmer than the rest. -->
        <button class="ide-activity-item ide-activity-feedback" :title="$t('feedback:button')" :aria-label="$t('feedback:button')" @click="feedbackOpen = true">
          <el-icon :size="17"><ei-chat-line-round /></el-icon>
        </button>
      </nav>

      <div class="ide-sidebar" :class="{ hidden: !sidebarOpen }">
        <ExplorerSidebar v-show="ui.sidebarView === 'explorer'" />
        <ProjectsSidebar v-if="ui.sidebarView === 'projects'" />
        <LibrarySidebar v-if="ui.sidebarView === 'library'" />
        <HistorySidebar v-if="ui.sidebarView === 'history'" />
        <ScheduledSidebar v-if="ui.sidebarView === 'scheduled'" />
        <FindInFilesSidebar v-if="ui.sidebarView === 'search'" />
        <div class="ide-sash-x" @pointerdown.prevent="drag($event, 'x')" />
      </div>

      <div class="ide-editor-col">
        <!-- Editor groups (split editor). Restored tabs need their connection loaded before they run anything. -->
        <EditorArea class="ide-editor" :ready="conns.loaded">
          <template #default="{ tab: t, shown }">
            <div class="ide-tab-view">
              <QueryView v-if="t.kind === 'query' || t.kind === 'file'" :tab="t" />
              <FileDiffView v-else-if="t.kind === 'fileDiff'" :tab="t" />
              <NotebookView v-else-if="t.kind === 'notebook'" :tab="t" />
              <ObjectView v-else-if="t.kind === 'object'" :tab="t" />
              <DesignerTabView v-else-if="t.kind === 'designer'" :tab="t" />
              <DiagramTabView v-else-if="t.kind === 'diagram'" :tab="t" />
              <QueryBuilderView v-else-if="t.kind === 'queryBuilder'" :tab="t" />
              <MonitorView v-else-if="t.kind === 'monitor'" :tab="t" :active="shown" />
              <ProfilerView v-else-if="t.kind === 'profiler'" :tab="t" />
              <MigrationView v-else-if="t.kind === 'migration'" :tab="t" />
              <ContextView v-else-if="t.kind === 'context'" :tab="t" />
              <CompareView v-else-if="t.kind === 'compare'" :tab="t" />
              <DataCompareView v-else-if="t.kind === 'dataCompare'" :tab="t" />
              <ConfigCompareView v-else-if="t.kind === 'configCompare'" :tab="t" />
              <SecurityView v-else-if="t.kind === 'security'" :tab="t" />
              <BackupsView v-else-if="t.kind === 'backups'" :tab="t" />
              <IndexUsageView v-else-if="t.kind === 'indexes'" :tab="t" />
              <DependenciesView v-else-if="t.kind === 'dependencies'" :tab="t" />
              <SearchView v-else-if="t.kind === 'search'" :tab="t" />
              <HealthView v-else-if="t.kind === 'health'" :tab="t" />
              <OptimizerView v-else-if="t.kind === 'optimizer'" :tab="t" />
              <SubsetView v-else-if="t.kind === 'subset'" :tab="t" />
              <ScheduledTaskView v-else-if="t.kind === 'scheduledTask'" :tab="t" />
              <ServerJobView v-else-if="t.kind === 'serverJob'" :tab="t" :active="shown" />
              <SchedulerObjectView v-else-if="t.kind === 'schedulerObject'" :tab="t" />
              <SchedulerLogView v-else-if="t.kind === 'schedulerLog'" :tab="t" :active="shown" />
              <ConnectionView v-else-if="t.kind === 'connection'" :tab="t" />
            </div>
          </template>
          <template #empty><WelcomeView /></template>
        </EditorArea>
        <template v-if="panelOpen">
          <div class="ide-sash-y" @pointerdown.prevent="drag($event, 'y')" />
          <OutputPanel :style="{ height: panelHeight + 'px' }" @close="panelOpen = false" />
        </template>
      </div>

      <div v-if="ui.aiOpen" class="ide-ai">
        <div class="ide-sash-ai" @pointerdown.prevent="dragAi" />
        <AiSidebar @close="ui.aiOpen = false" />
      </div>
    </div>

    <StatusBar :panel-open="panelOpen" @toggle-panel="panelOpen = !panelOpen" />
    <FolderDialog />
    <MoveDialog />
    <DatabaseDialogs />
    <LibraryDialogs />
    <ProjectDialogs />
    <SettingsDialog />
    <McpApprovals />
    <FeedbackDialog v-model="feedbackOpen" />
    <FileDropOverlay />
  </div>
  </el-config-provider>
</template>

<style scoped>
.ide { display: grid; grid-template-rows: 1fr 22px; height: 100vh; }
.ide-main { display: grid; min-height: 0; overflow: hidden; }
.ide-activity { display: flex; flex-direction: column; align-items: center; background: var(--ide-activity); padding-bottom: 6px; }
.ide-activity-logo { display: flex; align-items: center; justify-content: center; width: 48px; height: 48px; }
.ide-activity-item {
  position: relative; width: 48px; height: 48px; display: flex; align-items: center; justify-content: center;
  border: none; background: transparent; color: #858585; cursor: pointer;
}
.ide-activity-item:hover, .ide-activity-item.active { color: #ffffff; }
.ide-activity-badge {
  position: absolute; right: 7px; bottom: 9px; min-width: 16px; height: 16px; padding: 0 4px; box-sizing: border-box; border-radius: 8px;
  background: var(--ide-focus, #0078d4); color: #ffffff; font-size: 9.5px; font-weight: 600; line-height: 16px; text-align: center; pointer-events: none;
}
.ide-activity-feedback { height: 36px; }
.ide-activity-feedback:not(:hover) { color: #6a6a6a; }
.ide-activity-item.active::before { content: ''; position: absolute; left: 0; top: 0; bottom: 0; width: 2px; background: #ffffff; }
.ide-sidebar { position: relative; display: flex; flex-direction: column; min-width: 0; min-height: 0; overflow: hidden; background: var(--ide-sidebar); }
.ide-sidebar > :first-child { flex: 1; }
.ide-sidebar.hidden { visibility: hidden; }
.ide-sash-x { position: absolute; top: 0; right: -2px; width: 4px; height: 100%; cursor: col-resize; z-index: 10; }
.ide-sash-x:hover, .ide-sash-y:hover { background: var(--ide-focus); }
.ide-ai { position: relative; min-width: 0; min-height: 0; }
.ide-sash-ai { position: absolute; left: -2px; top: 0; bottom: 0; width: 5px; cursor: col-resize; z-index: 5; }
.ide-sash-ai:hover { background: var(--ide-focus); }
.ide-editor-col { display: flex; flex-direction: column; min-width: 0; min-height: 0; background: var(--ide-editor); }
.ide-editor { flex: 1; min-height: 0; overflow: hidden; }  /* EditorArea: its own grid (EditorArea.vue) */
.ide-tab-view { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.ide-tab-view > * { flex: 1; min-height: 0; }
.ide-sash-y { height: 4px; margin-top: -2px; margin-bottom: -2px; cursor: row-resize; z-index: 10; position: relative; }
</style>
