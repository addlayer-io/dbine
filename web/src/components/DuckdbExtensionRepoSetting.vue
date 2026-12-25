<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useSettingsStore } from '../stores/settings';
import {
  DUCKDB_DEFAULT_EXTENSION_REPOSITORY, DUCKDB_EXTENSION_REPOSITORY_SETTING, extensionRepositoryValue, validExtensionRepository,
} from '../composables/duckdbExtensionRepo';

// Settings › General: where the DuckDB instances DBine opens itself download
// their extensions from (docs/results-store.md › Extension repository).
// Saved when the field loses focus or on Enter, only when it's valid; empty
// goes back to DuckDB's own repository.

const settings = useSettingsStore();
const stored = computed(() => settings.get<string | null>(DUCKDB_EXTENSION_REPOSITORY_SETTING, null) ?? '');
const draft = ref(stored.value);
watch(stored, (v) => { draft.value = v; });

const invalid = computed(() => !validExtensionRepository(draft.value));

function save() {
  if (invalid.value) return;
  const value = extensionRepositoryValue(draft.value);
  draft.value = value ?? '';
  if (value === (stored.value || null)) return;
  void settings.set(DUCKDB_EXTENSION_REPOSITORY_SETTING, value);
}
</script>

<template>
  <div class="dx-row">
    <div>
      <strong>{{ $t('settings:general.duckdbRepository') }}</strong>
      <span>{{ $t('settings:general.duckdbRepositoryHelp') }}</span>
      <span v-if="invalid" class="dx-warn">{{ $t('settings:general.duckdbRepositoryInvalid') }}</span>
    </div>
    <el-input
      v-model="draft"
      :placeholder="DUCKDB_DEFAULT_EXTENSION_REPOSITORY"
      :aria-label="$t('settings:general.duckdbRepository')"
      clearable
      style="width: 260px"
      @blur="save"
      @clear="save"
      @keyup.enter="save"
    />
  </div>
</template>

<style scoped>
/* The settings rows' look (SettingsDialog.vue `.st-row`). */
.dx-row { display: flex; align-items: center; justify-content: space-between; gap: 20px; padding: 12px 0; border-bottom: 1px solid var(--nm-border); }
.dx-row > div { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
.dx-row strong { font-size: 13px; color: var(--nm-text-strong); font-weight: 500; }
.dx-row span { font-size: 12px; color: var(--nm-text-dim); }
.dx-row span.dx-warn { color: var(--nm-warn-fg); }
</style>
