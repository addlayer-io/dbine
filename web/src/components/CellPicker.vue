<script setup lang="ts">
import { nextTick, ref, watch } from 'vue';

// The list under the grid's cell editor (composables/cellPicker): a foreign
// key's rows, an enum's values, or a SET's values with their checks. It never
// takes the focus: the editor's input keeps it (mousedown is prevented) and
// its keys move the highlight, so free typing goes on.

const props = defineProps<{
  items: { text: string; detail: string | null; checked?: boolean }[];
  /** The highlighted item; `items.length` is the server search item. */
  highlight: number | null;
  header: string | null;
  loading: boolean;
  error: string | null;
  /** A SET: the items show their checks. */
  multi: boolean;
  /** A billed engine's "Buscar «…» en el servidor" item, after the others; null: none. */
  serverSearch: string | null;
}>();
const emit = defineEmits<{ choose: [index: number]; server: [] }>();

const list = ref<HTMLElement | null>(null);
// The highlighted item stays in view as the arrows move it.
watch(() => props.highlight, (h) => nextTick(() => {
  if (h !== null) list.value?.querySelector<HTMLElement>(`[data-i="${h}"]`)?.scrollIntoView({ block: 'nearest' });
}));
</script>

<template>
  <div class="cell-picker" @mousedown.prevent>
    <div v-if="header" class="cp-head" :class="{ error: !!error, loading }">{{ header }}</div>
    <div ref="list" class="cp-list" role="listbox" :aria-multiselectable="multi || undefined" :aria-busy="loading || undefined">
      <div
        v-for="(item, i) in items"
        :key="i"
        :data-i="i"
        class="cp-opt cp-item"
        :class="{ on: highlight === i }"
        role="option"
        :aria-selected="highlight === i"
        :aria-checked="multi ? !!item.checked : undefined"
        @click="emit('choose', i)"
      ><span v-if="multi" class="cp-check" :class="{ checked: item.checked }" aria-hidden="true" /><span class="cp-label"><span class="cp-text">{{ item.text }}</span><span
        v-if="item.detail" class="cp-detail"> · {{ item.detail }}</span></span></div>
      <div
        v-if="serverSearch"
        :data-i="items.length"
        class="cp-opt cp-server"
        :class="{ on: highlight === items.length }"
        role="option"
        :aria-selected="highlight === items.length"
        @click="emit('server')"
      >{{ serverSearch }}</div>
    </div>
  </div>
</template>

<style scoped>
.cell-picker {
  position: absolute; z-index: 6; max-width: 520px; display: flex; flex-direction: column; box-sizing: border-box;
  background: var(--ide-widget, var(--nm-bg-elev)); color: var(--nm-text); border: 1px solid var(--ide-widget-border, var(--nm-border));
  border-radius: 4px; box-shadow: 0 6px 20px var(--nm-shadow-color, rgba(0, 0, 0, 0.35));
  font-family: var(--nm-mono); font-size: var(--nm-grid-font-size);
}
.cp-head {
  flex: none; padding: 3px 8px; font-family: var(--nm-font); font-size: 11px; color: var(--nm-text-dim);
  border-bottom: 1px solid var(--nm-border-soft);
}
.cp-head.error { color: var(--nm-error-fg); }
.cp-list { flex: 1; min-height: 0; overflow: auto; overscroll-behavior: contain; }
.cp-opt {
  display: flex; align-items: center; gap: 6px; height: var(--rg-row, 22px); padding: 0 8px; cursor: pointer; white-space: nowrap;
}
.cp-opt:hover { background: var(--ide-hover); }
.cp-opt.on { background: var(--ide-selection-focus, var(--ide-selection)); color: var(--nm-text-strong); }
.cp-label { min-width: 0; overflow: hidden; text-overflow: ellipsis; }
.cp-detail { color: var(--nm-text-dim); }
.cp-opt.on .cp-detail { color: inherit; }
.cp-server { font-family: var(--nm-font); color: var(--nm-link); border-top: 1px solid var(--nm-border-soft); }
.cp-check {
  position: relative; flex: none; width: 12px; height: 12px; box-sizing: border-box;
  border: 1px solid var(--nm-border-hover); border-radius: 2px;
}
.cp-check.checked { background: var(--nm-accent); border-color: var(--nm-accent); }
.cp-check.checked::after {
  content: ''; position: absolute; left: 3px; top: 0; width: 4px; height: 7px;
  border: solid #fff; border-width: 0 2px 2px 0; transform: rotate(45deg);
}
</style>
