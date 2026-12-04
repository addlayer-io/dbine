<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, reactive, ref } from 'vue';
import type { FindGroup } from '../api/find';
import { cancelFind, findState, openHit, runFind } from '../composables/findInFiles';
import { previewParts } from '../composables/findPreview';
import { useConnectionsStore } from '../stores/connections';
import { useProjectsStore } from '../stores/projects';

// "Buscar en archivos" (the magnifier in the activity bar, ⌘⇧F;
// docs/find-in-files.md): a text or a regular expression in the projects'
// files, the Library and the saved queries. Enter searches (nothing runs
// while typing); a click on a hit opens it at its line.

const conns = useConnectionsStore();
const projects = useProjectsStore();
const input = ref<HTMLInputElement | null>(null);
onMounted(() => input.value?.focus());
// Another view replaces the panel: its running search stops.
onBeforeUnmount(cancelFind);

type Option = 'caseSensitive' | 'wholeWord' | 'regex';
/** An option toggled searches again when there's something to search. */
function toggle(o: Option) {
  findState[o] = !findState[o];
  if (findState.text) void runFind();
}

const SECTIONS = [
  { source: 'project', title: 'search:files.projects' },
  { source: 'library', title: 'search:files.library' },
  { source: 'query', title: 'search:files.queries' },
] as const;
const sections = computed(() => {
  const groups = findState.result?.groups ?? [];
  return SECTIONS.map((s) => ({ ...s, groups: groups.filter((g) => g.source === s.source) })).filter((s) => s.groups.length);
});

function keyOf(g: FindGroup): string {
  if (g.source === 'project') return `p:${g.project_id}:${g.path}`;
  return g.source === 'library' ? `l:${g.script_id}` : `q:${g.query_id}`;
}
function label(g: FindGroup): string {
  if (g.source === 'project') return `${projects.byId(g.project_id)?.name ?? ''} › ${g.path}`;
  if (g.source === 'library') return g.folder ? `${g.folder}/${g.name}` : g.name;
  return `${conns.byId(g.connection_id)?.name ?? g.connection_id} › ${g.database} › ${g.name}`;
}
/** Collapsed groups, by key. */
const collapsed = reactive(new Set<string>());
function toggleGroup(g: FindGroup) {
  const k = keyOf(g);
  if (collapsed.has(k)) collapsed.delete(k);
  else collapsed.add(k);
}
</script>

<template>
  <div class="ff">
    <div class="ff-header">
      <span class="ff-title">{{ $t('search:files.title') }}</span>
    </div>
    <div class="ff-box">
      <input
        ref="input"
        v-model="findState.text"
        class="ff-input"
        :placeholder="$t('search:files.placeholder')"
        :aria-label="$t('search:files.placeholder')"
        spellcheck="false"
        @keydown.enter.prevent="runFind()"
      />
      <button class="ff-opt" :class="{ on: findState.caseSensitive }" :aria-pressed="findState.caseSensitive" :aria-label="$t('search:caseSensitive')" :title="$t('search:caseSensitive')" @click="toggle('caseSensitive')">Aa</button>
      <button class="ff-opt ff-word" :class="{ on: findState.wholeWord }" :aria-pressed="findState.wholeWord" :aria-label="$t('search:wholeWord')" :title="$t('search:wholeWord')" @click="toggle('wholeWord')">ab</button>
      <button class="ff-opt" :class="{ on: findState.regex }" :aria-pressed="findState.regex" :aria-label="$t('search:files.regex')" :title="$t('search:files.regex')" @click="toggle('regex')">.*</button>
    </div>
    <div class="ff-status" aria-live="polite">
      <span v-if="findState.running">{{ $t('search:files.searching') }}</span>
      <span v-else-if="findState.error" class="ff-error">{{ findState.error }}</span>
      <template v-else-if="findState.result">
        <span v-if="!findState.result.hits">{{ $t('search:files.none') }}</span>
        <span v-else>{{ $t('search:files.hits', { count: findState.result.hits }) }} {{ $t('search:files.inFiles', { count: findState.result.groups.length }) }}</span>
      </template>
    </div>
    <div v-if="findState.result?.truncated && !findState.running" class="ff-note">
      {{ $t(findState.result.timed_out ? 'search:files.timedOut' : 'search:files.truncated') }}
    </div>
    <div class="ff-list">
      <section v-for="s in sections" :key="s.source">
        <div class="ff-section">{{ $t(s.title) }}</div>
        <div v-for="g in s.groups" :key="keyOf(g)">
          <button class="ff-group" :title="label(g)" :aria-expanded="!collapsed.has(keyOf(g))" @click="toggleGroup(g)">
            <el-icon class="ff-caret" :class="{ open: !collapsed.has(keyOf(g)) }"><ei-arrow-right /></el-icon>
            <span class="ff-name">{{ label(g) }}</span>
            <span class="ff-count">{{ g.hits.length }}</span>
          </button>
          <template v-if="!collapsed.has(keyOf(g))">
            <button v-for="(h, i) in g.hits" :key="i" class="ff-hit" :title="h.preview" @click="openHit(g, h)">
              <span class="ff-pos">{{ h.line }}:{{ h.column }}</span>
              <span class="ff-preview">{{ previewParts(h)[0] }}<mark>{{ previewParts(h)[1] }}</mark>{{ previewParts(h)[2] }}</span>
            </button>
          </template>
        </div>
      </section>
    </div>
  </div>
</template>

<style scoped>
.ff { display: flex; flex-direction: column; height: 100%; min-height: 0; }
.ff-header { display: flex; align-items: center; padding: 0 8px 0 16px; height: 35px; flex: none; }
.ff-title { font-size: 11px; font-weight: 600; letter-spacing: .06em; text-transform: uppercase; color: var(--nm-text-dim); }
.ff-box {
  display: flex; align-items: center; gap: 2px; margin: 0 10px 6px; padding: 0 3px 0 0; flex: none;
  border: 1px solid var(--nm-border-soft); border-radius: 4px; background: var(--ide-input);
}
.ff-box:focus-within { border-color: var(--ide-focus); }
.ff-input { flex: 1; min-width: 0; height: 26px; padding: 0 8px; border: 0; background: none; color: var(--nm-text-strong); font: inherit; font-size: 12.5px; outline: none; }
.ff-opt {
  flex: none; min-width: 22px; height: 20px; padding: 0 3px; border: 1px solid transparent; border-radius: 3px;
  background: none; color: var(--nm-text-dim); font: 600 11.5px/1 var(--nm-font-mono, ui-monospace, Menlo, monospace); cursor: pointer;
}
.ff-opt:hover { background: var(--ide-hover); color: var(--nm-text-strong); }
.ff-opt.on { color: var(--nm-text-strong); border-color: var(--ide-focus); background: color-mix(in srgb, var(--ide-focus) 18%, transparent); }
.ff-word { text-decoration: underline; text-underline-offset: 2px; }
.ff-status { padding: 0 12px 6px; flex: none; font-size: 11.5px; color: var(--nm-text-dim); min-height: 14px; }
.ff-error { color: var(--nm-danger); }
.ff-note { margin: 0 10px 6px; padding: 4px 8px; flex: none; border-radius: 4px; font-size: 11.5px; color: var(--nm-text); background: var(--ide-hover); }
.ff-list { flex: 1; min-height: 0; overflow: auto; padding-bottom: 12px; }
.ff-section { padding: 6px 12px 2px; font-size: 11px; font-weight: 600; color: var(--nm-text-muted); }
.ff-group { display: flex; align-items: center; gap: 6px; width: 100%; padding: 3px 10px; border: 0; background: none; color: var(--nm-text-strong); font: inherit; font-size: 12.5px; cursor: pointer; text-align: left; }
.ff-group:hover { background: var(--ide-hover); }
.ff-caret { flex: none; transition: transform .12s; color: var(--nm-text-dim); }
.ff-caret.open { transform: rotate(90deg); }
.ff-name { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ff-count { flex: none; padding: 0 5px; border-radius: 8px; font-size: 11px; color: var(--nm-text-muted); background: var(--ide-hover); }
.ff-hit { display: flex; align-items: baseline; gap: 6px; width: 100%; padding: 2px 10px 2px 30px; border: 0; background: none; color: var(--nm-text); font: inherit; cursor: pointer; text-align: left; }
.ff-hit:hover { background: var(--ide-hover); }
.ff-pos { flex: none; font-size: 11px; color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.ff-preview { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: pre; font-family: var(--nm-font-mono, ui-monospace, Menlo, monospace); font-size: 12px; }
.ff-preview mark { border-radius: 2px; color: inherit; background: color-mix(in srgb, var(--nm-yellow) 35%, transparent); }
</style>
