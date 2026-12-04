<script setup lang="ts">
import { computed, nextTick, ref } from 'vue';
import { ElMessage, ElMessageBox } from 'element-plus';
import { confirmBox } from '../composables/confirm';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { projectsApi, unsavedFilesApi } from '../api/projects';
import { notebookApi } from '../api/notebook';
import { emptyNotebook } from '../composables/notebookModel';
import { projectDefaultTarget } from '../composables/notebookTargets';
import type { ChangeMark, FsEntry } from '../api/types';
import { parentDir, useProjectsStore } from '../stores/projects';
import { useTabsStore } from '../stores/tabs';
import ContextMenu, { type MenuItem } from './ContextMenu.vue';
import { BULK_FORMAT_EXTS, collectFiles, fileFormatTarget, formatFiles, splitByGit, type BulkFormatSummary } from '../composables/bulkFormat';
import { formatCode } from '../composables/formatCode';
import { profileFor } from '../composables/formatProfiles';
import { extOf } from '../composables/scriptExts';
import { isMac } from '../composables/shortcuts';
import { fileDocs } from '../composables/tabDocument';
import { unsavedInAnyWindow } from '../composables/unsavedFiles';
import { useConnectionsStore } from '../stores/connections';
import { runTask } from '../stores/tasks';

// A project's files, one folder level at a time (loaded when opened), with
// git's marks: M modified, A/U new, D deleted (shown in place, from the
// status), C in conflict. A folder with changes inside gets a dot; what
// .gitignore leaves out is dimmed. A click opens the file in a preview tab,
// a double click pins it.

const props = defineProps<{ projectId: string }>();
const projects = useProjectsStore();
const tabs = useTabsStore();
const { t } = useTranslation();

interface Row { entry: FsEntry; depth: number; ghost: boolean; open: boolean }

const exp = computed(() => projects.expandedOf(props.projectId));
const st = computed(() => projects.status[props.projectId]?.data ?? null);
const root = computed(() => projects.dirOf(props.projectId, ''));

/** Files deleted in the working tree (status `D`) under `dir`, not listed by the folder. */
function ghosts(dir: string, listed: FsEntry[]): FsEntry[] {
  const names = new Set(listed.map((e) => e.name));
  return (st.value?.changes ?? [])
    .filter((c) => c.mark === 'D' && parentDir(c.path) === dir)
    .map((c) => ({ name: c.path.slice(c.path.lastIndexOf('/') + 1), path: c.path, is_dir: false, symlink: false, size: 0, ignored: false }))
    .filter((e) => !names.has(e.name));
}

const rows = computed<Row[]>(() => {
  const out: Row[] = [];
  const walk = (dir: string, depth: number) => {
    const listed = projects.dirOf(props.projectId, dir)?.data ?? [];
    for (const e of listed) {
      const open = e.is_dir && exp.value.dirs.includes(e.path);
      out.push({ entry: e, depth, ghost: false, open });
      if (open) walk(e.path, depth + 1);
    }
    for (const g of ghosts(dir, listed)) out.push({ entry: g, depth, ghost: true, open: false });
  };
  walk('', 0);
  return out;
});

const markOf = (path: string): ChangeMark | null => projects.markOf(props.projectId, path);
const selected = ref<string | null>(null);
/** Entries picked with ⌘-click (Ctrl-click), for "Formatear" on all of them. */
const picked = ref<string[]>([]);

function onClick(r: Row, ev: MouseEvent) {
  if ((isMac ? ev.metaKey : ev.ctrlKey) && !r.ghost) {
    const p = r.entry.path;
    if (!picked.value.length && selected.value && selected.value !== p) picked.value = [selected.value];
    picked.value = picked.value.includes(p) ? picked.value.filter((x) => x !== p) : [...picked.value, p];
    selected.value = p;
    return;
  }
  picked.value = [];
  selected.value = r.entry.path;
  if (r.entry.is_dir) { projects.toggleDir(props.projectId, r.entry.path); return; }
  if (r.ghost) { tabs.openFileDiff(props.projectId, r.entry.path); return; }
  tabs.openFile(props.projectId, r.entry.path, true, projects.activeTarget(props.projectId).target);
}
function onDblClick(r: Row) {
  if (r.entry.is_dir || r.ghost) return;
  tabs.openFile(props.projectId, r.entry.path, false, projects.activeTarget(props.projectId).target);
}

// -- inline rename (F2 / Enter, or "Renombrar…") ---------------------------------------
const renaming = ref<{ path: string; text: string } | null>(null);
const renameInput = ref<HTMLInputElement[] | null>(null);
function startRename(path: string) {
  const name = path.slice(path.lastIndexOf('/') + 1);
  renaming.value = { path, text: name };
  nextTick(() => {
    const el = renameInput.value?.[0];
    el?.focus();
    const dot = name.lastIndexOf('.');
    el?.setSelectionRange(0, dot > 0 ? dot : name.length);
  });
}
async function commitRename() {
  const r = renaming.value;
  if (!r) return;
  renaming.value = null;
  const name = r.text.trim();
  const dir = parentDir(r.path);
  const to = dir ? `${dir}/${name}` : name;
  if (!name || to === r.path) return;
  try {
    await projectsApi.renamePath(props.projectId, r.path, to);
    tabs.renamePath(props.projectId, r.path, to);
    projects.invalidateDirs(props.projectId, [r.path, to]);
    projects.refreshStatusSoon(props.projectId);
    selected.value = to;
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
function onKey(e: KeyboardEvent) {
  if (renaming.value || !selected.value) return;
  if (e.key === 'F2' || e.key === 'Enter') { e.preventDefault(); startRename(selected.value); }
}

// -- new, delete ---------------------------------------------------------------------------
async function askName(title: string, placeholder: string): Promise<string | null> {
  try {
    const { value } = await ElMessageBox.prompt(t('projects:files.nameLabel'), title, {
      inputPlaceholder: placeholder, confirmButtonText: t('projects:files.create'), cancelButtonText: t('common:cancel'),
      inputValidator: (v: string) => (!!v?.trim() && !/[\\:*?"<>|]/.test(v) && !v.split('/').some((p) => p === '..' || p === '.git')) || t('projects:files.badName'),
    });
    return value.trim();
  } catch {
    return null;
  }
}
async function newFile(dir: string) {
  const name = await askName(t('projects:files.newFile'), 'consulta.sql');
  if (!name) return;
  const path = dir ? `${dir}/${name}` : name;
  try {
    await projectsApi.createFile(props.projectId, path, '');
    if (dir) projects.toggleDir(props.projectId, dir, true);
    projects.invalidateDirs(props.projectId, [path]);
    projects.refreshStatusSoon(props.projectId);
    tabs.openFile(props.projectId, path, false, projects.activeTarget(props.projectId).target);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
/** "Nuevo notebook…": an .ipynb with one SQL cell, on the project's base. */
async function newNotebook(dir: string) {
  let name = await askName(t('notebook:newInProject'), 'analisis.ipynb');
  if (!name) return;
  if (!/\.ipynb$/i.test(name)) name += '.ipynb';
  const path = dir ? `${dir}/${name}` : name;
  try {
    // In a git repo (or not known yet): without results by default.
    const git = projects.byId(props.projectId)?.is_repo ?? true;
    const text = await notebookApi.serialize(emptyNotebook(git, projectDefaultTarget(props.projectId, `p:${props.projectId}:${path}`)), { rows: 100, bytes: 1_000_000 });
    await projectsApi.createFile(props.projectId, path, text);
    if (dir) projects.toggleDir(props.projectId, dir, true);
    projects.invalidateDirs(props.projectId, [path]);
    projects.refreshStatusSoon(props.projectId);
    tabs.openNotebook({ projectId: props.projectId, projectPath: path });
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
async function newFolder(dir: string) {
  const name = await askName(t('projects:files.newFolder'), 'migraciones');
  if (!name) return;
  const path = dir ? `${dir}/${name}` : name;
  try {
    await projectsApi.createDir(props.projectId, path);
    if (dir) projects.toggleDir(props.projectId, dir, true);
    projects.invalidateDirs(props.projectId, [path]);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
async function remove(e: FsEntry) {
  try {
    await confirmBox(
      t(e.is_dir ? 'projects:files.deleteFolderAsk' : 'projects:files.deleteFileAsk', { name: e.path }),
      t('projects:files.deleteTitle'),
      { type: 'warning', confirmButtonText: t('common:delete'), cancelButtonText: t('common:cancel'), confirmButtonClass: 'el-button--danger' },
    );
  } catch { return; }
  try {
    await projectsApi.deletePath(props.projectId, e.path);
    projects.invalidateDirs(props.projectId, [e.path]);
    projects.refreshStatusSoon(props.projectId);
  } catch (err) {
    ElMessage.error(errorMessage(err));
  }
}
function copy(text: string) {
  navigator.clipboard?.writeText(text).then(() => ElMessage.success({ message: t('common:copied'), duration: 1200 }), () => {});
}

// -- "Formatear": the SQL and CQL scripts of a folder or of the picked entries --------------
/** A listed entry by its path (also inside a folder closed since). */
function entryAt(path: string): FsEntry | undefined {
  return projects.dirOf(props.projectId, parentDir(path))?.data?.find((e) => e.path === path);
}

async function formatEntries(targets: FsEntry[]) {
  const id = props.projectId;
  let paths: string[];
  try {
    paths = await collectFiles(targets, (d) => projectsApi.listDir(id, d));
  } catch (err) {
    ElMessage.error(errorMessage(err));
    return;
  }
  const n = paths.length;
  if (!n) {
    ElMessage.info(t('format:bulk.none'));
    return;
  }
  // Undo is by git: what git couldn't take back (untracked, ignored, with
  // changes not committed yet) is set apart unless the user includes it.
  await projects.refreshStatus(id);
  const st = projects.status[id]?.data ?? null;
  const { safe, risky } = splitByGit(paths, st, new Set(targets.filter((x) => !x.is_dir && x.ignored).map((x) => x.path)));
  let include = false;
  const anyway = { type: 'warning' as const, confirmButtonText: t('format:bulk.formatAnyway'), cancelButtonText: t('common:cancel') };
  try {
    if (!safe.length) {
      const ask = st?.is_repo ? 'format:bulk.onlyRisky' : 'format:bulk.askNoGit';
      await confirmBox(t(ask, { count: risky.length }), t('format:bulk.menu'), anyway);
      include = true;
    } else {
      const setApart = risky.length ? `\n\n${t('format:bulk.setApart', { count: risky.length })}` : '';
      try {
        await confirmBox(t('format:bulk.ask', { count: safe.length }) + setApart, t('format:bulk.menu'), {
          type: 'info', confirmButtonText: t('format:bulk.menu'), cancelButtonText: risky.length ? t('format:bulk.includeAll') : t('common:cancel'),
          distinguishCancelAndClose: true, customStyle: { whiteSpace: 'pre-wrap' },
        });
      } catch (action) {
        if (action !== 'cancel' || !risky.length) return;
        await confirmBox(t('format:bulk.includeWarn', { count: risky.length }), t('format:bulk.menu'), anyway);
        include = true;
      }
    }
  } catch { return; }
  const setApart = new Set(include ? [] : risky);
  // Each file as its tab would format it: the project's engine and its connection's profile.
  const target = projects.activeTarget(id).target;
  const driver = target ? useConnectionsStore().driverOf(target.connection_id) : undefined;
  const format = (text: string, path: string) => {
    const f = fileFormatTarget(extOf(path), driver);
    return formatCode(text, f.language, f.dialect, profileFor(f.useConnection ? target?.connection_id : null));
  };
  void runTask<BulkFormatSummary>({
    kind: 'format-files',
    title: t('format:bulk.task', { count: n - setApart.size }),
    background: true,
    cancel: () => {},
    summary: (s) => t('format:bulk.summary', { changed: s.changed.length, unchanged: s.unchanged, skipped: s.skipped.length }),
    outcome: (s) => (s.cancelled ? 'cancelled' : 'done'),
    run: async (task) => {
      const io = {
        listDir: (d: string) => projectsApi.listDir(id, d),
        readFile: (p: string) => projectsApi.readFile(id, p),
        writeFile: (a: { path: string; text: string; eol: 'lf' | 'crlf'; bom: boolean; expectedHash: string }) => projectsApi.writeFile({ id, ...a }),
      };
      const s = await formatFiles(paths, io, format, {
        // Unsaved in a tab of this window, or of any other (what each one reports).
        isUnsaved: async (p) =>
          [...fileDocs.values()].some((d) => d.projectId() === id && d.path() === p && d.dirty())
          || unsavedInAnyWindow(await unsavedFilesApi.all().catch(() => []), id, p),
        uncommitted: (p) => setApart.has(p),
        cancelled: () => task.isCancelling,
        progress: (done) => task.progress({ done, total: n, unit: 'files' }),
      });
      for (const p of s.changed) task.log(p);
      for (const x of s.skipped) task.log(t(`format:bulk.${x.reason}`, { path: x.path, detail: x.detail ?? '' }), 'warn');
      projects.refreshStatusSoon(id);
      return s;
    },
  });
}

const menu = ref<{ x: number; y: number; items: MenuItem[] } | null>(null);
function onContext(ev: MouseEvent, r: Row | null) {
  ev.preventDefault();
  ev.stopPropagation();
  const e = r?.entry;
  const dir = !e ? '' : e.is_dir ? e.path : parentDir(e.path);
  if (e) selected.value = e.path;
  const changed = e && !e.is_dir && markOf(e.path);
  const items: MenuItem[] = [
    { label: t('projects:files.newFile'), action: () => newFile(dir) },
    { label: t('notebook:newInProject'), action: () => newNotebook(dir) },
    { label: t('projects:files.newFolder'), action: () => newFolder(dir) },
  ];
  if (e && !r?.ghost) {
    items.push({ label: t('projects:files.rename'), shortcut: 'F2', divided: true, action: () => startRename(e.path) });
    items.push({ label: t('projects:files.delete'), danger: true, action: () => remove(e) });
  }
  if (changed) {
    items.push({ label: t('projects:changes.viewChanges'), divided: true, action: () => tabs.openFileDiff(props.projectId, e!.path) });
    if (changed !== 'C') items.push({ label: t('projects:changes.discardEllipsis'), action: () => projects.discard(props.projectId, [e!.path]) });
  }
  // "Formatear": the picked entries when the click is on one of them, else this entry, else the whole project.
  const targets: FsEntry[] = r && picked.value.length > 1 && picked.value.includes(r.entry.path)
    ? picked.value.map(entryAt).filter((x): x is FsEntry => !!x)
    : e ? [e] : [{ name: '', path: '', is_dir: true, symlink: false, size: 0, ignored: false }];
  if (!r?.ghost && targets.some((x) => x.is_dir || BULK_FORMAT_EXTS.includes(extOf(x.path)))) {
    items.push({ label: t('format:bulk.menu'), divided: true, action: () => formatEntries(targets) });
  }
  items.push({ label: t('projects:files.reveal'), divided: true, action: () => projectsApi.reveal(props.projectId, e?.path ?? null).catch((x) => ElMessage.error(errorMessage(x))) });
  if (e) items.push({ label: t('projects:files.copyPath'), action: () => copy(e.path) });
  items.push({ label: t('common:refresh'), divided: true, action: () => { for (const d of ['', ...exp.value.dirs]) void projects.loadDir(props.projectId, d, true); } });
  menu.value = { x: ev.clientX, y: ev.clientY, items };
}

/** The open file tab's file is highlighted. */
const activePath = computed(() => {
  const a = tabs.active;
  if (a?.kind === 'notebook') return a.projectId === props.projectId ? a.projectPath ?? null : null;
  return a && (a.kind === 'file' || a.kind === 'fileDiff') && a.projectId === props.projectId ? a.path : null;
});
</script>

<template>
  <div class="ft" tabindex="0" @keydown="onKey" @contextmenu="onContext($event, null)">
    <div v-if="root?.status === 'loading' && !root.data" class="ft-note"><el-icon class="is-loading"><ei-loading /></el-icon> {{ $t('common:loading') }}</div>
    <div v-else-if="root?.status === 'error'" class="ft-note err">{{ root.error }}</div>
    <div v-else-if="root?.data && !rows.length" class="ft-note">{{ $t('projects:files.empty') }}</div>
    <div
      v-for="r in rows"
      :key="r.entry.path"
      class="ft-row"
      :class="{
        dir: r.entry.is_dir, ghost: r.ghost, ignored: r.entry.ignored,
        selected: selected === r.entry.path, picked: picked.includes(r.entry.path), active: activePath === r.entry.path,
        [`m-${markOf(r.entry.path) ?? ''}`]: !!markOf(r.entry.path),
      }"
      :style="{ paddingLeft: `${8 + r.depth * 12}px` }"
      :title="r.entry.symlink ? $t('projects:files.symlink', { path: r.entry.path }) : r.entry.path"
      @click="onClick(r, $event)"
      @dblclick="onDblClick(r)"
      @contextmenu="onContext($event, r)"
    >
      <el-icon v-if="r.entry.is_dir" class="ft-caret" :class="{ open: r.open }"><ei-arrow-right /></el-icon>
      <span v-else class="ft-caret" />
      <el-icon v-if="r.entry.is_dir" class="ft-ic dir"><ei-folder-opened v-if="r.open" /><ei-folder v-else /></el-icon>
      <el-icon v-else-if="r.entry.symlink" class="ft-ic"><ei-link /></el-icon>
      <el-icon v-else class="ft-ic file"><ei-document /></el-icon>
      <input
        v-if="renaming?.path === r.entry.path"
        ref="renameInput"
        v-model="renaming.text"
        class="ft-rename"
        spellcheck="false"
        @click.stop
        @dblclick.stop
        @keydown.enter.prevent.stop="commitRename"
        @keydown.esc.prevent.stop="renaming = null"
        @blur="commitRename"
      />
      <span v-else class="ft-name">{{ r.entry.name }}</span>
      <span v-if="r.entry.is_dir && projects.dirHasChanges(projectId, r.entry.path)" class="ft-dot" :title="$t('projects:files.dirChanged')" />
      <span v-else-if="markOf(r.entry.path)" class="ft-mark" :title="$t(`projects:mark.${markOf(r.entry.path)}`)">{{ markOf(r.entry.path) === 'C' ? '!' : markOf(r.entry.path) }}</span>
    </div>
    <ContextMenu v-if="menu" :x="menu.x" :y="menu.y" :items="menu.items" @close="menu = null" />
  </div>
</template>

<style scoped>
.ft { padding-bottom: 4px; }
.ft-note { padding: 4px 22px; font-size: 12px; color: var(--nm-text-dim); }
.ft-note.err { color: var(--nm-danger); }
.ft-row { display: flex; align-items: center; gap: 4px; height: 22px; padding-right: 10px; cursor: pointer; user-select: none; color: var(--nm-text); }
.ft-row:hover { background: var(--ide-hover); }
.ft-row.active { background: color-mix(in srgb, var(--ide-selection) 70%, transparent); }
.ft-row.selected, .ft-row.picked { background: var(--ide-selection); }
.ft:focus .ft-row.selected { outline: 1px solid var(--ide-focus); outline-offset: -1px; }
.ft-caret { width: 12px; flex: none; font-size: 10px; color: var(--nm-text-dim); transition: transform 0.1s; }
.ft-caret.open { transform: rotate(90deg); }
.ft-ic { flex: none; font-size: 14px; }
.ft-ic.dir { color: var(--nm-folder); }
.ft-ic.file { color: var(--nm-text-dim); }
.ft-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ft-row.ignored { opacity: 0.5; }
.ft-row.m-M .ft-name, .ft-row.m-M .ft-mark { color: var(--nm-git-modified); }
.ft-row.m-A .ft-name, .ft-row.m-A .ft-mark, .ft-row.m-U .ft-name, .ft-row.m-U .ft-mark { color: var(--nm-git-added); }
.ft-row.m-R .ft-name, .ft-row.m-R .ft-mark { color: var(--nm-accent-2); }
.ft-row.m-D .ft-name, .ft-row.m-D .ft-mark, .ft-row.m-C .ft-name, .ft-row.m-C .ft-mark { color: var(--nm-danger); }
.ft-row.ghost .ft-name { text-decoration: line-through; }
.ft-mark { flex: none; width: 12px; text-align: center; font-family: var(--nm-mono); font-size: 11px; font-weight: 700; }
.ft-dot { flex: none; width: 6px; height: 6px; margin: 0 3px; border-radius: 50%; background: var(--nm-git-modified); }
.ft-rename {
  flex: 1; min-width: 0; height: 18px; padding: 0 4px; box-sizing: border-box; border: 1px solid var(--ide-focus, var(--nm-accent));
  border-radius: 2px; background: var(--ide-input); color: var(--nm-text-strong); font: inherit; outline: none;
}
</style>
