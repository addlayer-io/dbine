<script setup lang="ts">
import { computed, onBeforeUnmount, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { confirmBox } from '../composables/confirm';
import { useTranslation } from 'i18next-vue';
import CodeEditor from './CodeEditor.vue';
import { errorMessage } from '../api/client';
import { saveTextFile } from '../composables/files';
import { formatCode } from '../composables/formatCode';
import { formatErrorSummary } from '../composables/formatError';
import {
  DEFAULT_PROFILE, DEFAULT_PROFILE_ID, FORMAT_ACTIVE_SETTING, FORMAT_BY_CONNECTION_SETTING, FORMAT_ON_PASTE_SETTING, FORMAT_PROFILES_SETTING,
  NUMBER_FIELDS, PREVIEW_SQL,
  exportProfiles, freeName, mergeProfiles, parseProfiles, profileNameError, storedProfiles, withUniqueNames,
  type FormatProfile,
} from '../composables/formatProfiles';
import { useSettingsStore } from '../stores/settings';

// Configuración › Formato: the formatter's named profiles (the built-in one
// can't be edited), which one is in use, their options with a live preview,
// and JSON export/import to share a team's style.

const { t } = useTranslation();
const settings = useSettingsStore();
const onPaste = computed({
  get: () => settings.get<boolean>(FORMAT_ON_PASTE_SETTING, false),
  set: (v: boolean) => { void settings.set(FORMAT_ON_PASTE_SETTING, v); },
});
const list = ref<FormatProfile[]>(storedProfiles());

/** The profile in use by default; a deleted one counts as the built-in. */
const activeId = computed(() => {
  const id = settings.get<string>(FORMAT_ACTIVE_SETTING, DEFAULT_PROFILE_ID);
  return list.value.some((p) => p.id === id) ? id : DEFAULT_PROFILE_ID;
});
const shown = ref<string>(activeId.value);
const editable = computed(() => list.value.find((p) => p.id === shown.value) ?? null);
/** The shown profile's values (the built-in one's are read-only). */
const profile = computed<FormatProfile>(() => editable.value ?? { ...DEFAULT_PROFILE });
const builtIn = computed(() => !editable.value);
const tabular = computed(() => profile.value.indentStyle !== 'standard');

const nameError = computed(() => (editable.value ? profileNameError(list.value, editable.value.name, editable.value.id) : null));

/** Saved a moment after the last change, never with a name to fix. */
let timer: ReturnType<typeof setTimeout> | null = null;
/** Saved with every profile: a blank or repeated name is saved as the default
 *  or a free one (the field still shows what was typed, and why it's wrong).
 *  False when the setting couldn't be written. */
async function saveNow(): Promise<boolean> {
  if (timer) clearTimeout(timer);
  timer = null;
  try {
    await settings.set(FORMAT_PROFILES_SETTING, withUniqueNames(list.value, t('format:newName')));
    return true;
  } catch (err) {
    ElMessage.error(errorMessage(err));
    return false;
  }
}
function save() {
  if (timer) clearTimeout(timer);
  timer = setTimeout(() => { void saveNow(); }, 400);
}
watch(list, save, { deep: true });
onBeforeUnmount(() => { if (timer) void saveNow(); });

function useAsDefault() {
  void settings.set(FORMAT_ACTIVE_SETTING, shown.value);
}

function addProfile() {
  const p: FormatProfile = { ...profile.value, id: crypto.randomUUID(), name: freeName(t('format:newName'), list.value) };
  list.value.push(p);
  shown.value = p.id;
}

async function removeProfile() {
  const p = editable.value;
  if (!p) return;
  try {
    await confirmBox(t('format:removeAsk', { name: p.name }), t('format:remove'), {
      type: 'warning', confirmButtonText: t('format:remove'), cancelButtonText: t('common:cancel'),
    });
  } catch { return; }
  list.value = list.value.filter((x) => x.id !== p.id);
  shown.value = DEFAULT_PROFILE_ID;
  void saveNow();
  if (settings.get<string>(FORMAT_ACTIVE_SETTING, DEFAULT_PROFILE_ID) === p.id) void settings.set(FORMAT_ACTIVE_SETTING, DEFAULT_PROFILE_ID);
  // The connections that used it fall back to the profile in use.
  const map = settings.get<Record<string, string>>(FORMAT_BY_CONNECTION_SETTING, {});
  if (Object.values(map).includes(p.id)) {
    void settings.set(FORMAT_BY_CONNECTION_SETTING, Object.fromEntries(Object.entries(map).filter(([, id]) => id !== p.id)));
  }
}

function exportAll() {
  void saveTextFile(exportProfiles(list.value), 'dbine-format-profiles.json', [{ name: 'JSON', extensions: ['json'] }]);
}

/** A profiles file is a few KiB; anything this big isn't one. */
const IMPORT_MAX_BYTES = 256 * 1024;
const fileInput = ref<HTMLInputElement | null>(null);
async function importFile(e: Event) {
  const input = e.target as HTMLInputElement;
  const file = input.files?.[0];
  input.value = '';
  if (!file) return;
  if (file.size > IMPORT_MAX_BYTES) {
    ElMessage.error(t('format:import.tooLarge'));
    return;
  }
  try {
    const incoming = parseProfiles(await file.text(), list.value);
    const r = mergeProfiles(list.value, incoming, () => crypto.randomUUID());
    list.value = r.profiles;
    if (await saveNow()) ElMessage.success(t('format:import.done', { added: r.added, replaced: r.replaced }));
  } catch (err) {
    ElMessage.error(errorMessage(err));
  }
}

// -- the preview: the sample formatted with the shown profile ---------------------------------------
const preview = ref('');
const previewError = ref('');
let previewTimer: ReturnType<typeof setTimeout> | null = null;
let previewSeq = 0;
watch(profile, (p) => {
  if (previewTimer) clearTimeout(previewTimer);
  previewTimer = setTimeout(async () => {
    const seq = ++previewSeq;
    try {
      const text = await formatCode(PREVIEW_SQL, 'sql', 'postgres', { ...p });
      if (seq !== previewSeq) return;
      preview.value = text;
      previewError.value = '';
    } catch (err) {
      if (seq !== previewSeq) return;
      previewError.value = formatErrorSummary(errorMessage(err));
    }
  }, 150);
}, { deep: true, immediate: true });
onBeforeUnmount(() => { if (previewTimer) clearTimeout(previewTimer); });

const cases = ['preserve', 'upper', 'lower'] as const;
const caseFields = ['keywordCase', 'dataTypeCase', 'functionCase', 'identifierCase'] as const;
const indentStyles = ['standard', 'tabularLeft', 'tabularRight'] as const;
const logical = ['before', 'after'] as const;
</script>

<template>
  <div class="fs">
    <h3>{{ $t('format:nav') }}</h3>
    <p class="fs-muted">{{ $t('format:help') }}</p>

    <div class="fs-paste">
      <el-switch v-model="onPaste" size="small" :aria-label="$t('format:onPaste')" />
      <div>
        <div>{{ $t('format:onPaste') }}</div>
        <div class="fs-muted">{{ $t('format:onPasteHelp') }}</div>
      </div>
    </div>

    <div class="fs-head">
      <el-select v-model="shown" size="small" class="fs-pick" :aria-label="$t('format:profile')">
        <el-option :value="DEFAULT_PROFILE_ID" :label="$t('format:defaultName')" />
        <el-option v-for="p in list" :key="p.id" :value="p.id" :label="p.name || '…'" />
      </el-select>
      <el-tag v-if="shown === activeId" size="small" type="success">{{ $t('format:inUse') }}</el-tag>
      <el-button v-else size="small" @click="useAsDefault">{{ $t('format:useAsDefault') }}</el-button>
      <el-button size="small" @click="addProfile"><el-icon><ei-plus /></el-icon>&nbsp;{{ $t('format:newName') }}</el-button>
      <el-button size="small" :disabled="builtIn" @click="removeProfile"><el-icon><ei-delete /></el-icon>&nbsp;{{ $t('format:remove') }}</el-button>
      <el-button size="small" :disabled="!list.length" @click="exportAll"><el-icon><ei-download /></el-icon>&nbsp;{{ $t('format:exportButton') }}</el-button>
      <el-button size="small" @click="fileInput?.click()"><el-icon><ei-upload /></el-icon>&nbsp;{{ $t('format:importButton') }}</el-button>
      <input ref="fileInput" type="file" accept=".json,application/json" hidden @change="importFile" />
    </div>

    <p v-if="builtIn" class="fs-note">{{ $t('format:builtInNote') }}</p>

    <div class="fs-grid">
      <template v-if="editable">
        <label for="fs-name">{{ $t('format:name') }}</label>
        <div>
          <el-input id="fs-name" v-model="editable.name" size="small" maxlength="60" />
          <div v-if="nameError" class="fs-warn">{{ $t(nameError === 'empty' ? 'format:nameEmpty' : 'format:nameTaken') }}</div>
        </div>
      </template>

      <template v-for="f in caseFields" :key="f">
        <label>{{ $t(`format:${f}`) }}</label>
        <el-select v-model="profile[f]" size="small" :disabled="builtIn" :aria-label="$t(`format:${f}`)">
          <el-option v-for="c in cases" :key="c" :value="c" :label="$t(`format:case.${c}`)" />
        </el-select>
      </template>

      <label>{{ $t('format:indentStyle') }}</label>
      <el-select v-model="profile.indentStyle" size="small" :disabled="builtIn" :aria-label="$t('format:indentStyle')">
        <el-option v-for="s in indentStyles" :key="s" :value="s" :label="$t(`format:indent.${s}`)" />
      </el-select>

      <label>{{ $t('format:tabWidth') }}</label>
      <el-input-number
        v-model="profile.tabWidth" v-bind="NUMBER_FIELDS.tabWidth" size="small" :precision="0"
        :disabled="builtIn || profile.useTabs || tabular" :aria-label="$t('format:tabWidth')"
      />

      <label>{{ $t('format:useTabs') }}</label>
      <el-switch v-model="profile.useTabs" size="small" :disabled="builtIn || tabular" :aria-label="$t('format:useTabs')" />

      <label>{{ $t('format:logicalOperatorNewline') }}</label>
      <el-select v-model="profile.logicalOperatorNewline" size="small" :disabled="builtIn" :aria-label="$t('format:logicalOperatorNewline')">
        <el-option v-for="l in logical" :key="l" :value="l" :label="$t(`format:logical.${l}`)" />
      </el-select>

      <label>{{ $t('format:expressionWidth') }}</label>
      <el-input-number
        v-model="profile.expressionWidth" v-bind="NUMBER_FIELDS.expressionWidth" size="small" :precision="0"
        :disabled="builtIn" :aria-label="$t('format:expressionWidth')"
      />

      <label>{{ $t('format:linesBetweenQueries') }}</label>
      <el-input-number
        v-model="profile.linesBetweenQueries" v-bind="NUMBER_FIELDS.linesBetweenQueries" size="small" :precision="0"
        :disabled="builtIn" :aria-label="$t('format:linesBetweenQueries')"
      />

      <label>{{ $t('format:denseOperators') }}</label>
      <el-switch v-model="profile.denseOperators" size="small" :disabled="builtIn" :aria-label="$t('format:denseOperators')" />

      <label>{{ $t('format:newlineBeforeSemicolon') }}</label>
      <el-switch v-model="profile.newlineBeforeSemicolon" size="small" :disabled="builtIn" :aria-label="$t('format:newlineBeforeSemicolon')" />
    </div>

    <h4 class="fs-sub">{{ $t('format:preview') }}</h4>
    <div class="fs-preview">
      <div v-if="previewError" class="fs-warn">{{ previewError }}</div>
      <CodeEditor v-else :model-value="preview" language="sql" dialect="postgres" read-only />
    </div>
  </div>
</template>

<style scoped>
.fs h3 { margin: 0 0 4px; font-size: 16px; color: var(--nm-text-strong); }
.fs-muted { color: var(--nm-text-dim); font-size: 12.5px; line-height: 1.5; margin: 0 0 10px; }
.fs-paste { display: flex; align-items: flex-start; gap: 10px; font-size: 12.5px; }
.fs-paste .fs-muted { margin: 2px 0 0; }
.fs-head { display: flex; align-items: center; flex-wrap: wrap; gap: 6px; margin: 12px 0 8px; }
.fs-head .el-button + .el-button { margin-left: 0; }
.fs-pick { width: 200px; flex: none; }
.fs-note { color: var(--nm-text-dim); font-size: 12px; margin: 0 0 8px; }
.fs-grid { display: grid; grid-template-columns: minmax(180px, max-content) minmax(0, 260px); align-items: center; gap: 6px 14px; font-size: 12.5px; }
.fs-grid label { color: var(--nm-text); }
.fs-warn { font-size: 11.5px; color: var(--nm-warning); margin-top: 2px; }
.fs-sub { margin: 16px 0 6px; font-size: 13px; color: var(--nm-text-strong); }
.fs-preview { height: 220px; border: 1px solid var(--nm-border-soft); border-radius: 4px; overflow: hidden; display: flex; flex-direction: column; }
.fs-preview > * { flex: 1; min-height: 0; }
</style>
