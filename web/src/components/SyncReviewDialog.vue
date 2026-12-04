<script setup lang="ts">
import { computed } from 'vue';
import { useTranslation } from 'i18next-vue';
import type { SyncScript } from '../api/compare';
import type { Language } from '../api/types';
import { tb } from '../i18n/backend';
import { syncScriptText } from '../composables/syncScriptText';
import CodeEditor from './CodeEditor.vue';

// The script of the ER diagram's changes (docs/er-diagram.md, "Script and
// run"), as the engine writes it, with its warnings: read before it runs.
// "Ejecutar" asks the parent to run it; "Abrir como consulta" hands the text
// to a new query tab instead.

const open = defineModel<boolean>('open', { required: true });
const props = withDefaults(defineProps<{
  script: SyncScript;
  /** Where it runs: «database» (connection). */
  where: string;
  language: Language;
  dialect: string;
  /** Between statements (GO…); empty: a blank line. */
  sep: string;
  running: boolean;
  /** Why the last run failed. */
  error: string | null;
  /** Tables and columns the changes drop, with their data. */
  lost?: string[];
  /** Part of it already ran (the diagram was read again): it can't run as it is. */
  stale?: boolean;
  /** After a partial run: the statements that didn't apply. */
  notRun?: string[];
}>(), { lost: () => [], stale: false, notRun: () => [] });
/** A statement's first line, for the list of what didn't run. */
const firstLine = (st: string) => {
  const line = st.trim().split('\n')[0];
  return line.length > 160 ? `${line.slice(0, 160)}…` : line;
};
const emit = defineEmits<{ run: []; 'open-script': [text: string] }>();
const { t } = useTranslation();

const text = computed(() => syncScriptText(
  props.script.statements,
  props.script.warnings.map((w) => tb(w)),
  props.language === 'sql' ? '--' : '//',
  t(props.script.warnings.length ? 'designer:alter.nothingRuns' : 'designer:alter.noChanges'),
  props.sep,
));
</script>

<template>
  <el-dialog v-model="open" :title="$t('diagram:review.title')" width="760px" append-to-body :close-on-click-modal="false">
    <div class="srd">
      <p class="srd-intro">{{ $t('diagram:review.intro', { where }) }}</p>
      <el-alert v-if="lost.length" type="warning" :closable="false" show-icon :title="$t('diagram:review.lost')">
        <ul class="srd-lost nm-selectable"><li v-for="x in lost" :key="x"><code>{{ x }}</code></li></ul>
      </el-alert>
      <div class="srd-code">
        <CodeEditor :model-value="text" :language="language" :dialect="dialect" read-only />
      </div>
      <el-alert v-if="error" type="error" :title="error" :closable="false" show-icon class="nm-selectable" />
      <el-alert v-if="notRun.length" type="warning" :closable="false" show-icon :title="$t('diagram:review.notRun')">
        <ul class="srd-lost nm-selectable"><li v-for="(x, i) in notRun" :key="i"><code>{{ firstLine(x) }}</code></li></ul>
      </el-alert>
    </div>
    <template #footer>
      <div class="srd-foot">
        <el-button @click="emit('open-script', text)">
          <el-icon><ei-document-add /></el-icon>&nbsp;{{ $t('diagram:review.openAsQuery') }}
        </el-button>
        <div class="nm-spacer" />
        <el-button :disabled="running" @click="open = false">{{ $t('common:cancel') }}</el-button>
        <el-button type="primary" :loading="running" :disabled="!script.statements.length || stale" @click="emit('run')">
          {{ $t('designer:alter.run', { count: script.statements.length }) }}
        </el-button>
      </div>
    </template>
  </el-dialog>
</template>

<style scoped>
.srd { display: flex; flex-direction: column; gap: 10px; }
.srd-intro { margin: 0; font-size: 12.5px; color: var(--nm-text); }
.srd-lost { margin: 4px 0 0; padding-left: 18px; font-size: 12px; }
.srd-lost code { color: var(--nm-text-strong); }
.srd-code { height: 360px; border: 1px solid var(--nm-border); border-radius: 4px; overflow: hidden; }
.srd-code > :deep(*) { height: 100%; }
.srd-foot { display: flex; align-items: center; gap: 8px; }
</style>
