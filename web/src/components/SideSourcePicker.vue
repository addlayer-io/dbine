<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { open } from '@tauri-apps/plugin-dialog';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { timelineApi, type FileCommit } from '../api/timeline';
import { projectPath, type SideSource } from '../composables/compareSides';
import { useProjectsStore } from '../stores/projects';

// What one side of "Comparar esquemas" reads (composables/compareSides.ts):
// a live database (the parent shows its connection and database pickers), a
// schema snapshot, a scripts folder DBine generated, or either of them at a
// commit, branch or tag of a project.

const model = defineModel<SideSource>({ required: true });
const { t } = useTranslation();
const projects = useProjectsStore();

type Kind = SideSource['type'];
const kind = computed<Kind>({
  get: () => model.value.type,
  set: (k: Kind) => {
    if (k === model.value.type) return;
    if (k === 'live') model.value = { type: 'live' };
    else if (k === 'git') model.value = { type: 'git', projectId: '', rev: 'HEAD', path: '' };
    else model.value = { type: k, path: '' };
  },
});
const KINDS: Kind[] = ['live', 'snapshot', 'folder', 'git'];

const path = computed({
  get: () => (model.value.type === 'live' ? '' : model.value.path),
  set: (v: string) => {
    if (model.value.type !== 'live') model.value = { ...model.value, path: v };
  },
});

const pickLabel = computed(() => (model.value.type === 'folder' ? t('compare:source.pickFolder') : t('compare:source.pickFile')));

async function pickFile() {
  try {
    const picked = await open({ multiple: false, directory: false, filters: [{ name: t('compare:source.snapshot'), extensions: ['json'] }] });
    if (typeof picked === 'string') path.value = picked;
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
async function pickFolder() {
  try {
    const picked = await open({ multiple: false, directory: true });
    if (typeof picked === 'string') path.value = picked;
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

// -- git ------------------------------------------------------------------------------------
const git = computed(() => (model.value.type === 'git' ? model.value : null));
const repos = computed(() => projects.list.filter((p) => p.exists && p.is_repo));
function setGit(patch: Partial<Extract<SideSource, { type: 'git' }>>) {
  if (git.value) model.value = { ...git.value, ...patch };
}
watch(kind, (k) => { if (k === 'git' && !projects.loaded) void projects.load(); }, { immediate: true });

async function pickProjectFile() {
  const g = git.value;
  const root = g ? projects.byId(g.projectId)?.path : undefined;
  if (!g || !root) return;
  try {
    const picked = await open({ multiple: false, directory: false, defaultPath: root, filters: [{ name: t('compare:source.snapshot'), extensions: ['json'] }] });
    if (typeof picked !== 'string') return;
    const rel = projectPath(root, picked);
    if (!rel) { ElMessage.warning(t('compare:source.outsideProject')); return; }
    setGit({ path: rel });
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

/** The file's commits (newest first), for the revision list. */
const commits = ref<FileCommit[]>([]);
const loadingLog = ref(false);
watch(
  () => (git.value ? `${git.value.projectId}\u0000${git.value.path}` : ''),
  async (k) => {
    commits.value = [];
    const g = git.value;
    if (!k || !g?.projectId || !g.path) return;
    loadingLog.value = true;
    try {
      const log = await timelineApi.fileLog(g.projectId, g.path);
      if (git.value && `${git.value.projectId}\u0000${git.value.path}` === k) commits.value = log;
    } catch {
      /* no history: HEAD and typed revisions still work */
    } finally {
      loadingLog.value = false;
    }
  },
  { immediate: true },
);
/** A commit picked from the list also takes the file's path in that commit (a rename may have moved it). */
function pickRev(rev: string) {
  const c = commits.value.find((x) => x.hash === rev);
  setGit(c ? { rev, path: c.path } : { rev });
}
</script>

<template>
  <div class="ssp" :class="`ssp-${model.type}`">
    <el-select v-model="kind" class="ssp-kind" size="small" :title="$t('compare:source.kind')">
      <el-option v-for="k in KINDS" :key="k" :label="$t(`compare:source.${k}`)" :value="k" />
    </el-select>
    <template v-if="model.type === 'snapshot' || model.type === 'folder'">
      <el-input v-model="path" class="ssp-path" size="small" :placeholder="$t(model.type === 'snapshot' ? 'compare:source.snapshotPath' : 'compare:source.folderPath')" :title="path" />
      <el-button
        size="small" :aria-label="pickLabel" :title="pickLabel"
        @click="model.type === 'snapshot' ? pickFile() : pickFolder()"
      >
        <el-icon><ei-folder-opened v-if="model.type === 'folder'" /><ei-document v-else /></el-icon>
      </el-button>
    </template>
    <template v-else-if="git">
      <el-select :model-value="git.projectId" class="ssp-project" size="small" filterable :placeholder="$t('compare:source.project')" @update:model-value="(id: string) => setGit({ projectId: id, path: '', rev: 'HEAD' })">
        <el-option v-for="p in repos" :key="p.id" :label="p.name" :value="p.id" />
      </el-select>
      <el-input :model-value="git.path" class="ssp-path" size="small" :placeholder="$t('compare:source.path')" :title="git.path" @update:model-value="(v: string) => setGit({ path: v })" />
      <el-button size="small" :disabled="!git.projectId" :aria-label="$t('compare:source.pickFile')" :title="$t('compare:source.pickFile')" @click="pickProjectFile">
        <el-icon><ei-document /></el-icon>
      </el-button>
      <el-select
        :model-value="git.rev" class="ssp-rev" size="small" filterable allow-create default-first-option :loading="loadingLog"
        :placeholder="$t('compare:source.revision')" :title="$t('compare:source.revisionHint')" @update:model-value="pickRev"
      >
        <el-option label="HEAD" value="HEAD" />
        <el-option v-for="c in commits" :key="c.hash" :label="`${c.short} · ${c.subject}`" :value="c.hash" />
      </el-select>
    </template>
  </div>
</template>

<style scoped>
/* One line: the inputs shrink (the path first), the buttons don't. */
/* Never narrower than its inputs' minimums plus the buttons, so nothing spills onto what follows. */
.ssp { display: inline-flex; align-items: center; gap: 4px; min-width: 96px; }
.ssp.ssp-snapshot, .ssp.ssp-folder { min-width: 206px; }
.ssp.ssp-git { min-width: 374px; }
.ssp > * { flex: none; }
.ssp > .ssp-kind { flex: 0 1 130px; min-width: 96px; }
.ssp > .ssp-path { flex: 1 1 200px; min-width: 64px; }
.ssp > .ssp-project { flex: 0 1 140px; min-width: 80px; }
.ssp > .ssp-rev { flex: 0 1 160px; min-width: 80px; }
</style>
