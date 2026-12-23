<script setup lang="ts">
// The search bar over a result's grid (issue #142): the text, "Aa", ".*"
// (a regular expression), "Celda completa", the place among the matches,
// "Solo filas / columnas con coincidencias" and, under it, the columns with
// matches and how many (a click limits the search to that column). The
// chevron opens the Replace row: the replacement, "Reemplazar" (this match,
// then the next), "Reemplazar todo" and where it replaces. The pane owns the
// state (useGridSearch, and its replace state) and does the replacing.
import { computed, ref, type UnwrapNestedRefs } from 'vue';
import { locale, t } from '../i18n';
import type { GridSearch } from '../composables/useGridSearch';
import type { ReplaceScope } from '../composables/gridReplace';
import { isMac } from '../composables/shortcuts';

/** What the Replace row shows (the pane's replace state). */
export interface ReplaceBar {
  open: boolean;
  text: string;
  scope: ReplaceScope;
  cells: { size: number } | null;
  status: string;
  error: boolean;
  busy: { label: string; cancel: (() => void) | null } | null;
  undo: unknown;
}

const props = defineProps<{
  s: UnwrapNestedRefs<GridSearch>;
  /** The result's columns. */
  columns: number;
  /** The result was cut: the search sees these rows only. */
  loaded?: number | null;
  /** The Replace row's state; absent: no Replace row. */
  r?: ReplaceBar | null;
  /** Why the result's cells can't be replaced (read-only); null: they can. */
  replaceReason?: string | null;
  /** The keys that open the Replace row. */
  replaceKey?: string;
  /** "La columna actual": its name. */
  scopeColumn?: string;
}>();
const emit = defineEmits<{
  go: [dir: 1 | -1];
  close: [];
  toggleReplace: [];
  replaceText: [text: string];
  scope: [scope: ReplaceScope];
  replaceOne: [];
  replaceAll: [];
  undoReplace: [];
  stop: [];
}>();

const input = ref<HTMLInputElement | null>(null);
const replaceInput = ref<HTMLInputElement | null>(null);
function focus() {
  input.value?.focus();
  input.value?.select();
}
function focusReplace() {
  replaceInput.value?.focus();
  replaceInput.value?.select();
}
defineExpose({ focus, focusReplace });

const fmt = (n: number) => n.toLocaleString(locale());
const status = computed(() => {
  const s = props.s;
  if (s.reError) return t('results:replace.badRegex');
  if (s.busy) return t('results:search.searching', { percent: s.progress.toLocaleString(locale(), { style: 'percent' }) });
  if (!s.needle || !s.hits) return '';
  if (!s.total) return t('results:tree.noMatches');
  if (s.place) return t('results:search.place', { at: fmt(s.place), total: fmt(s.total) });
  return t('results:search.count', { count: s.total, n: fmt(s.total) });
});

function onKey(e: KeyboardEvent) {
  if (e.key === 'Enter') {
    e.preventDefault();
    const dir = e.shiftKey ? -1 : 1;
    props.s.afterSearch(() => emit('go', dir));
  } else if (e.key === 'Escape') {
    e.preventDefault();
    emit('close');
  }
}

function pickColumn(c: number) {
  props.s.setScope(props.s.scope === c ? null : c);
  props.s.afterSearch(() => emit('go', 1));
}

const allKey = isMac ? '⌘↩' : 'Ctrl+Enter';
const locked = computed(() => !!props.replaceReason || !!props.r?.busy);
const canRun = computed(() => !locked.value && !!props.s.re);
function onReplaceKey(e: KeyboardEvent) {
  if (e.key === 'Enter') {
    e.preventDefault();
    if (!canRun.value) return;
    if (isMac ? e.metaKey : e.ctrlKey) emit('replaceAll');
    else emit('replaceOne');
  } else if (e.key === 'Escape') {
    e.preventDefault();
    emit('close');
  }
}
const scopes = computed(() => [
  { id: 'all' as const, label: t('results:replace.scope.all') },
  { id: 'column' as const, label: props.r?.scope === 'column' && props.scopeColumn ? t('results:replace.scope.columnNamed', { name: props.scopeColumn }) : t('results:replace.scope.column') },
  {
    id: 'selection' as const,
    label: props.r?.scope === 'selection' && props.r.cells
      ? t('results:replace.scope.selectionCount', { count: props.r.cells.size, n: fmt(props.r.cells.size) })
      : t('results:replace.scope.selection'),
  },
]);
</script>

<template>
  <div class="gs" role="search">
    <div class="gs-bar">
      <button
        v-if="r"
        class="gs-btn gs-toggle"
        :aria-expanded="r.open"
        :aria-label="$t('results:replace.toggle', { key: replaceKey })"
        :title="$t('results:replace.toggle', { key: replaceKey })"
        @click="emit('toggleReplace')"
      ><el-icon><ei-arrow-down v-if="r.open" /><ei-arrow-right v-else /></el-icon></button>
      <input
        ref="input"
        :value="s.text"
        class="gs-input"
        :placeholder="$t('results:search.placeholder')"
        :aria-label="$t('results:search.placeholder')"
        spellcheck="false"
        @input="s.setText(($event.target as HTMLInputElement).value)"
        @keydown="onKey"
      />
      <button
        class="gs-btn gs-case"
        :class="{ on: s.caseSensitive }"
        :aria-pressed="s.caseSensitive"
        :aria-label="$t('results:search.caseSensitive')"
        :title="$t('results:search.caseSensitive')"
        @click="s.setCaseSensitive(!s.caseSensitive)"
      >Aa</button>
      <button
        class="gs-btn gs-case gs-regex"
        :class="{ on: s.regex }"
        :aria-pressed="s.regex"
        :aria-label="$t('results:replace.regex')"
        :title="$t('results:replace.regex')"
        @click="s.setRegex(!s.regex)"
      >.*</button>
      <button
        class="gs-btn gs-case"
        :class="{ on: s.wholeCell }"
        :aria-pressed="s.wholeCell"
        :aria-label="$t('results:replace.wholeCell')"
        :title="$t('results:replace.wholeCell')"
        @click="s.setWholeCell(!s.wholeCell)"
      >[ab]</button>
      <span class="gs-status" :class="{ err: !!s.reError }" :title="s.reError ?? undefined" aria-live="polite">{{ status }}</span>
      <button :disabled="!s.total || s.busy" :aria-label="$t('results:tree.prevMatch')" class="gs-btn" :title="$t('results:tree.prevMatch')" @click="emit('go', -1)"><el-icon><ei-arrow-up /></el-icon></button>
      <button :disabled="!s.total || s.busy" :aria-label="$t('results:tree.nextMatch')" class="gs-btn" :title="$t('results:tree.nextMatch')" @click="emit('go', 1)"><el-icon><ei-arrow-down /></el-icon></button>
      <el-checkbox size="small" class="gs-check" :model-value="s.onlyRows" @update:model-value="(v: unknown) => s.setOnlyRows(!!v)">{{ $t('results:search.onlyRows') }}</el-checkbox>
      <el-checkbox size="small" class="gs-check" :model-value="s.onlyColumns" @update:model-value="(v: unknown) => s.setOnlyColumns(!!v)">{{ $t('results:search.onlyColumns') }}</el-checkbox>
      <div class="nm-spacer" />
      <span v-if="loaded != null" class="gs-note" :title="$t('results:search.loadedHelp')">{{ $t('results:search.loaded', { count: loaded, rows: fmt(loaded) }) }}</span>
      <button class="gs-btn gs-close" :aria-label="$t('results:search.close')" :title="$t('results:search.close')" @click="emit('close')"><el-icon><ei-close /></el-icon></button>
    </div>
    <div v-if="r?.open" class="gs-bar gs-rep">
      <span class="gs-indent" />
      <input
        ref="replaceInput"
        :value="r.text"
        class="gs-input"
        :disabled="!!replaceReason"
        :placeholder="$t('results:replace.placeholder')"
        :aria-label="$t('results:replace.placeholder')"
        spellcheck="false"
        @input="emit('replaceText', ($event.target as HTMLInputElement).value)"
        @keydown="onReplaceKey"
      />
      <button class="gs-btn gs-act" :disabled="!canRun" :title="$t('results:replace.oneTitle')" @click="emit('replaceOne')">{{ $t('results:replace.one') }}</button>
      <button
        class="gs-btn gs-act"
        :disabled="!canRun"
        :title="$t(loaded != null && r.scope !== 'selection' ? 'results:replace.allTitleCut' : 'results:replace.allTitle', { key: allKey })"
        @click="emit('replaceAll')"
      >{{ $t('results:replace.all') }}</button>
      <span class="gs-label gs-in">{{ $t('results:replace.in') }}</span>
      <div class="gs-scopes" role="radiogroup" :aria-label="$t('results:replace.in')">
        <button
          v-for="x in scopes"
          :key="x.id"
          class="gs-chip"
          :class="{ on: r.scope === x.id }"
          role="radio"
          :aria-checked="r.scope === x.id"
          :disabled="locked"
          @click="emit('scope', x.id)"
        >{{ x.label }}</button>
      </div>
      <template v-if="r.busy">
        <span class="gs-status" aria-live="polite">{{ r.busy.label }}</span>
        <button v-if="r.busy.cancel" class="gs-btn gs-act" @click="emit('stop')">{{ $t('common:cancel') }}</button>
      </template>
      <span v-else-if="replaceReason" class="gs-note" :title="replaceReason">{{ $t('results:replace.cant', { reason: replaceReason }) }}</span>
      <span v-else-if="r.status" class="gs-status gs-msg" :class="{ err: r.error }" :title="r.status" aria-live="polite">{{ r.status }}</span>
      <button v-if="r.undo && !r.busy" class="gs-btn gs-act" :disabled="!!replaceReason" @click="emit('undoReplace')">{{ $t('results:replace.undo') }}</button>
    </div>
    <div v-if="s.needle && s.columnHits.length" class="gs-cols">
      <span class="gs-label">{{ $t('results:search.inColumns', { n: fmt(s.columnHits.length), count: columns }) }}</span>
      <button
        v-for="x in s.columnHits"
        :key="x.c"
        class="gs-chip"
        :class="{ on: s.scope === x.c }"
        :aria-pressed="s.scope === x.c"
        :title="s.scope === x.c ? $t('results:search.allColumns') : $t('results:search.onlyIn', { name: x.name })"
        @click="pickColumn(x.c)"
      >{{ x.name }} <span class="gs-n">{{ fmt(x.count) }}</span></button>
    </div>
  </div>
</template>

<style scoped>
.gs { border-bottom: 1px solid var(--nm-border-soft); font-size: 11.5px; background: var(--ide-sidebar); }
.gs-bar { display: flex; align-items: center; gap: 4px; padding: 3px 8px; }
.gs-input {
  width: 240px; padding: 2px 6px; font: inherit; color: var(--nm-text); background: var(--ide-input);
  border: 1px solid var(--nm-border); border-radius: 3px; outline: none;
}
.gs-input:focus { border-color: var(--ide-focus); }
.gs-status { color: var(--nm-text-dim); padding: 0 4px; white-space: nowrap; font-variant-numeric: tabular-nums; }
.gs-btn {
  display: inline-flex; align-items: center; justify-content: center; min-width: 22px; height: 20px; padding: 0 5px;
  font: inherit; color: var(--nm-text); background: transparent; border: 1px solid var(--nm-border); border-radius: 3px; cursor: pointer;
}
.gs-btn:hover:not(:disabled) { color: var(--nm-text-strong); border-color: var(--nm-border-hover); }
.gs-btn:disabled { opacity: 0.45; cursor: default; }
.gs-case { font-weight: 600; }
.gs-case.on { color: var(--nm-text-strong); border-color: var(--ide-focus); background: color-mix(in srgb, var(--ide-focus) 18%, transparent); }
.gs-close { border-color: transparent; }
.gs-check { margin: 0 0 0 8px; height: 20px; }
.gs-check :deep(.el-checkbox__label) { font-size: 11.5px; padding-left: 5px; }
.gs-note { color: var(--nm-text-dim); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.gs-cols { display: flex; align-items: center; gap: 4px; padding: 0 8px 4px; overflow-x: auto; white-space: nowrap; }
.gs-label { color: var(--nm-text-dim); margin-right: 2px; }
.gs-chip {
  display: inline-flex; align-items: center; gap: 5px; height: 19px; padding: 0 7px; font: inherit; color: var(--nm-text);
  background: transparent; border: 1px solid var(--nm-border); border-radius: 10px; cursor: pointer; flex-shrink: 0;
}
.gs-chip:hover { border-color: var(--nm-border-hover); color: var(--nm-text-strong); }
.gs-chip.on { border-color: var(--ide-focus); background: color-mix(in srgb, var(--ide-focus) 18%, transparent); color: var(--nm-text-strong); }
.gs-n { color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.gs-chip.on .gs-n { color: inherit; }
.gs-chip:disabled { opacity: 0.45; cursor: default; }
.gs-toggle { border-color: transparent; min-width: 18px; padding: 0 2px; }
.gs-indent { width: 18px; flex-shrink: 0; }
.gs-rep { padding-top: 0; }
.gs-act { padding: 0 8px; white-space: nowrap; }
.gs-in { margin-left: 6px; }
.gs-scopes { display: flex; gap: 4px; min-width: 0; overflow-x: auto; }
.gs-msg { overflow: hidden; text-overflow: ellipsis; min-width: 0; }
.gs-status.err { color: var(--nm-danger); }
.gs-input:disabled { opacity: 0.6; }
</style>
