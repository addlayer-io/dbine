<script setup lang="ts">
import { computed, onBeforeUnmount, reactive, ref, watch } from 'vue';
import { useTranslation } from 'i18next-vue';
import { api, errorMessage } from '../api/client';
import { tb } from '../i18n/backend';
import type { DriverInfo, OnConnectTemplate } from '../api/types';
import SecretSourcePicker from './SecretSourcePicker.vue';
import { emptyDraft } from '../composables/secretSources';
import { appendSnippet, fieldOf, MAX_TEXT, variablesOf, type OnConnectState } from '../composables/onConnect';

// The "On connect" tab of the connection form (docs/connections.md#on-connect):
// the statements, the "Agregar…" menu of the engine's templates (a small
// form, then the text is appended), and where each `${NAME}` the text uses
// takes its value, with the secret fields' picker plus "environment
// variable". Values typed here go to the keychain; the text keeps `${NAME}`.

const state = defineModel<OnConnectState>({ required: true });
const props = defineProps<{
  driver: DriverInfo;
  connectionId: string | null;
  duplicateOf: string | null;
  editing: boolean;
  /** The form's "read-only" is on: templates attach read-only. */
  readOnly: boolean;
}>();
const { t } = useTranslation();

const templates = computed<OnConnectTemplate[]>(() => props.driver.on_connect ?? []);
const variables = computed(() => variablesOf(state.value.text));
// Every variable the text uses has a draft (kept in the keychain at first).
watch(variables, (names) => {
  for (const n of names) if (!state.value.drafts[n]) state.value.drafts[n] = emptyDraft('saved');
}, { immediate: true });

/** Why the text can't run, as the backend reads it (quotes, an unclosed `${`…). */
const problem = ref<string | null>(null);
let timer: ReturnType<typeof setTimeout> | undefined;
let asked = 0;
watch(() => state.value.text, (text) => {
  clearTimeout(timer);
  if (!text.trim()) { problem.value = null; return; }
  if (text.length > MAX_TEXT) { problem.value = t('connection:onConnect.tooLong', { kb: MAX_TEXT / 1024 }); return; }
  timer = setTimeout(async () => {
    const n = ++asked;
    try {
      const r = await api.checkOnConnect(props.driver.id, text);
      if (n === asked) problem.value = r.error ? tb(r.error) : null;
    } catch (e) {
      if (n === asked) problem.value = errorMessage(e);
    }
  }, 400);
}, { immediate: true });
onBeforeUnmount(() => clearTimeout(timer));

// -- a template's small form --
const dialog = reactive<{ open: boolean; template: OnConnectTemplate | null; inputs: Record<string, string>; error: string | null; busy: boolean }>({
  open: false, template: null, inputs: {}, error: null, busy: false,
});

async function addTemplate(id: string) {
  const tpl = templates.value.find((x) => x.id === id);
  if (!tpl) return;
  dialog.template = tpl;
  dialog.inputs = Object.fromEntries(tpl.inputs.map((i) => [i.key, i.default]));
  dialog.error = null;
  if (!tpl.inputs.length) { await insert(); return; }
  dialog.open = true;
}

async function insert() {
  const tpl = dialog.template;
  if (!tpl) return;
  dialog.busy = true;
  dialog.error = null;
  try {
    const text = await api.renderOnConnectTemplate(props.driver.id, tpl.id, dialog.inputs, props.readOnly);
    state.value.text = appendSnippet(state.value.text, text);
    dialog.open = false;
  } catch (e) {
    dialog.error = errorMessage(e);
  } finally {
    dialog.busy = false;
  }
}
</script>

<template>
  <div class="oc">
    <p class="oc-help">{{ $t('connection:onConnect.help') }}</p>
    <div class="oc-bar">
      <el-dropdown v-if="templates.length" trigger="click" data-on-connect-add @command="addTemplate">
        <el-button size="small"><el-icon><ei-plus /></el-icon><span>{{ $t('connection:onConnect.add') }}</span></el-button>
        <template #dropdown>
          <el-dropdown-menu>
            <el-dropdown-item v-for="tpl in templates" :key="tpl.id" :command="tpl.id" :data-template="tpl.id">
              {{ $t(`connection:onConnect.templates.${tpl.id}`) }}
            </el-dropdown-item>
          </el-dropdown-menu>
        </template>
      </el-dropdown>
    </div>
    <el-input
      v-model="state.text"
      type="textarea"
      class="oc-text"
      :autosize="{ minRows: 6, maxRows: 18 }"
      :placeholder="$t('connection:onConnect.placeholder')"
      spellcheck="false"
      data-on-connect-text
    />
    <div v-if="problem" class="oc-problem" role="alert"><el-icon><ei-warning-filled /></el-icon>{{ problem }}</div>
    <p class="oc-help">{{ $t('connection:onConnect.variablesHelp') }}</p>

    <div v-if="variables.length" class="oc-vars">
      <h4 class="oc-title">{{ $t('connection:onConnect.variables') }}</h4>
      <div class="oc-grid">
        <template v-for="n in variables" :key="n">
          <SecretSourcePicker
            v-if="state.drafts[n]"
            v-model="state.drafts[n]"
            class="oc-wide"
            mode="field"
            :label="`\${${n}}`"
            :field="fieldOf(n)"
            :allow-ask="true"
            :allow-env="true"
            :required="false"
            :connection-id="connectionId"
            :duplicate-of="duplicateOf"
            :driver="driver.id"
            :editing="editing"
          >
            <template #local>
              <el-input
                v-if="state.drafts[n].kind === 'saved'"
                v-model="state.typed[n]"
                type="password"
                show-password
                autocomplete="off"
                :placeholder="editing ? $t('connection:form.secretKeptMasc') : ''"
                :data-on-connect-value="n"
              />
              <el-input
                v-else-if="state.drafts[n].kind === 'env'"
                v-model="state.drafts[n].env_name"
                :placeholder="$t('connection:onConnect.envPlaceholder')"
                spellcheck="false"
                :data-on-connect-env="n"
              />
            </template>
          </SecretSourcePicker>
        </template>
      </div>
    </div>

    <el-dialog
      v-model="dialog.open"
      :title="dialog.template ? $t(`connection:onConnect.templates.${dialog.template.id}`) : ''"
      width="460px"
      append-to-body
    >
      <el-form v-if="dialog.template" label-position="top" @submit.prevent="insert">
        <el-form-item v-for="i in dialog.template.inputs" :key="i.key" :label="$t(`connection:onConnect.inputs.${i.key}`)">
          <el-switch v-if="i.kind === 'bool'" :model-value="dialog.inputs[i.key] === 'true'" @update:model-value="dialog.inputs[i.key] = $event ? 'true' : 'false'" />
          <el-input v-else v-model="dialog.inputs[i.key]" spellcheck="false" :data-template-input="i.key" />
          <div v-if="i.kind === 'variable'" class="oc-help">{{ $t('connection:onConnect.variableInputHelp') }}</div>
        </el-form-item>
      </el-form>
      <div v-if="dialog.error" class="oc-problem" role="alert">{{ dialog.error }}</div>
      <template #footer>
        <el-button @click="dialog.open = false">{{ $t('common:cancel') }}</el-button>
        <el-button type="primary" :loading="dialog.busy" data-template-insert @click="insert">{{ $t('connection:onConnect.insert') }}</el-button>
      </template>
    </el-dialog>
  </div>
</template>

<style scoped>
.oc { display: flex; flex-direction: column; gap: 6px; }
.oc-help { font-size: 11.5px; color: var(--nm-text-dim); line-height: 1.45; margin: 0; }
.oc-bar { display: flex; gap: 8px; }
.oc-text :deep(textarea) { font-family: var(--nm-mono, monospace); font-size: 12.5px; }
.oc-problem { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--nm-danger, #f14c4c); }
.oc-title { margin: 10px 0 4px; font-size: 12.5px; font-weight: 600; color: var(--nm-text-strong); }
.oc-grid { display: grid; grid-template-columns: 1fr 1fr; column-gap: 16px; }
.oc-wide { grid-column: 1 / -1; }
</style>
