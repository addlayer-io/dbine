<script setup lang="ts">
import { ref, watch } from 'vue';
import { keepsQuiet, REASON_KEYS, type ConfirmRow } from '../composables/runConfirm';
import { CONFIRM_BUTTON, CONFIRM_ON_ENTER } from '../composables/confirm';

// The editor's confirmation before a run (docs/script-execution.md):
// `destructive`, a DROP, TRUNCATE or UPDATE/DELETE without WHERE on any
// connection; `production`, any statement that changes data or structure on
// a production database, with "No volver a preguntar en esta pestaña".
// Nothing ran: "Ejecutar" runs the whole script as it was sent.
// The focus starts on the dialog, not on "Ejecutar"; a deliberate Enter
// runs, the key press that opened it never does (composables/confirm.ts).

const props = defineProps<{
  mode: 'destructive' | 'production';
  /** The connection and the database ("Ventas › ventas"). */
  where: string;
  rows: ConfirmRow[];
}>();
const open = defineModel<boolean>('open', { required: true });
const emit = defineEmits<{ answer: [ok: boolean, quiet: boolean] }>();

const quiet = ref(false);
watch(open, (v) => { if (v) quiet.value = false; });

let answered = false;
watch(open, (v) => { if (v) answered = false; });
function answer(ok: boolean) {
  if (answered) return;
  answered = true;
  // "No volver a preguntar" only holds when the answer is Run.
  emit('answer', ok, keepsQuiet(props.mode, ok, quiet.value));
  open.value = false;
}
</script>

<template>
  <el-dialog
    v-model="open"
    :title="mode === 'production' ? $t('query:confirmRun.prodTitle') : $t('query:confirmRun.destructiveTitle')"
    width="640px"
    append-to-body
    :close-on-click-modal="false"
    :class="['rcd', CONFIRM_ON_ENTER]"
    @closed="answer(false)"
  >
    <p class="rcd-intro">
      {{ mode === 'production'
        ? $t('query:confirmRun.prodIntro', { count: rows.length, where })
        : $t('query:confirmRun.destructiveIntro', { count: rows.length }) }}
    </p>
    <div class="rcd-rows">
      <div v-for="(r, i) in rows" :key="i" class="rcd-row" :class="{ destructive: r.destructive }">
        <div class="rcd-head">
          <span class="rcd-line">{{ $t('results:messages.line', { line: r.line }) }}</span>
          <span class="rcd-kw">{{ r.keyword }}</span>
          <span v-if="r.reason" class="rcd-reason">{{ $t(REASON_KEYS[r.reason]) }}</span>
        </div>
        <pre class="rcd-code nm-selectable">{{ r.text }}<span v-if="r.more" class="rcd-more"> …</span></pre>
      </div>
    </div>
    <template #footer>
      <div class="rcd-footer">
        <el-checkbox v-if="mode === 'production'" v-model="quiet" class="rcd-quiet">{{ $t('query:confirmRun.quiet') }}</el-checkbox>
        <span class="rcd-gap" />
        <el-button @click="answer(false)">{{ $t('common:cancel') }}</el-button>
        <el-button type="danger" :class="CONFIRM_BUTTON" @click="answer(true)">
          {{ mode === 'production' ? $t('common:run') : $t('query:confirmRun.runAnyway') }}
        </el-button>
      </div>
    </template>
  </el-dialog>
</template>

<style scoped lang="scss">
.rcd-intro { margin: 0 0 10px; color: var(--nm-text); }
.rcd-rows { max-height: 50vh; overflow: auto; }
.rcd-row { margin-bottom: 8px; }
.rcd-head { display: flex; align-items: center; gap: 8px; margin-bottom: 2px; font-size: 11.5px; }
.rcd-line { color: var(--nm-text-dim); }
.rcd-kw {
  padding: 0 5px; border-radius: 3px; border: 1px solid var(--nm-border);
  font-family: var(--nm-mono); font-size: 11px; color: var(--nm-text-strong);
}
.rcd-reason { color: var(--nm-danger); }
.rcd-row.destructive .rcd-kw { border-color: var(--nm-danger); color: var(--nm-danger); }
.rcd-code {
  margin: 0; padding: 6px 10px; border: 1px solid var(--nm-border); border-radius: 4px;
  background: var(--ide-editor, var(--nm-bg-elev)); font-family: var(--nm-mono); font-size: 12.5px;
  color: var(--nm-text-strong); white-space: pre-wrap; word-break: break-word;
}
.rcd-more { color: var(--nm-text-dim); }
.rcd-footer { display: flex; align-items: center; gap: 8px; }
.rcd-gap { flex: 1; }
</style>
