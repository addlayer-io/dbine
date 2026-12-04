<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { FK_ACTIONS } from '../composables/designerDraft';
import { nameSize } from '../composables/diagramDraft';

// A relation drawn on the ER diagram (docs/er-diagram.md, "Editing"): its
// name, proposed by the engine's convention, and what ON DELETE and ON
// UPDATE do (none picked: the engine's default). It only adds the relation
// to the diagram's draft; nothing runs.

const open = defineModel<boolean>('open', { required: true });
const props = defineProps<{
  /** `orders(customer_id)`, as the relation starts. */
  from: string;
  /** `customers(id)`, where it points. */
  to: string;
  /** The proposed name. */
  name: string;
  /** Translated warnings (types that differ, a target that isn't unique). */
  warnings: string[];
  /** The engine's longest name (`nameLimit`). */
  limit?: { max: number; unit: 'bytes' | 'chars' } | null;
}>();
const emit = defineEmits<{
  confirm: [relation: { name: string; on_delete: string | null; on_update: string | null }];
}>();

const fkName = ref('');
const onDelete = ref('');
const onUpdate = ref('');
watch(open, (o) => {
  if (!o) return;
  fkName.value = props.name;
  onDelete.value = '';
  onUpdate.value = '';
}, { immediate: true });

/** The typed name is longer than the engine allows. */
const tooLong = computed(() => !!props.limit && nameSize(fkName.value.trim(), props.limit.unit) > props.limit.max);

function confirm() {
  const name = fkName.value.trim();
  if (!name || tooLong.value) return;
  emit('confirm', { name, on_delete: onDelete.value || null, on_update: onUpdate.value || null });
  open.value = false;
}
</script>

<template>
  <el-dialog v-model="open" :title="$t('diagram:relation.title')" width="460px" append-to-body>
    <div class="drd">
      <p class="drd-path"><code>{{ from }}</code><span class="drd-arrow">→</span><code>{{ to }}</code></p>
      <el-alert v-for="(w, i) in warnings" :key="i" type="warning" :title="w" :closable="false" show-icon />
      <el-form label-position="top" @submit.prevent="confirm">
        <el-form-item :label="$t('diagram:relation.name')" required>
          <el-input v-model="fkName" spellcheck="false" @keydown.enter.prevent="confirm" />
          <div v-if="tooLong && limit" class="drd-error">
            {{ $t(limit.unit === 'bytes' ? 'diagram:relation.tooLongBytes' : 'diagram:relation.tooLongChars', { max: limit.max }) }}
          </div>
        </el-form-item>
        <div class="drd-rules">
          <el-form-item :label="$t('diagram:relation.onDelete')">
            <el-select v-model="onDelete">
              <el-option value="" :label="$t('diagram:relation.engineDefault')" />
              <el-option v-for="a in FK_ACTIONS" :key="a" :label="a" :value="a" />
            </el-select>
          </el-form-item>
          <el-form-item :label="$t('diagram:relation.onUpdate')">
            <el-select v-model="onUpdate">
              <el-option value="" :label="$t('diagram:relation.engineDefault')" />
              <el-option v-for="a in FK_ACTIONS" :key="a" :label="a" :value="a" />
            </el-select>
          </el-form-item>
        </div>
      </el-form>
    </div>
    <template #footer>
      <el-button @click="open = false">{{ $t('common:cancel') }}</el-button>
      <el-button type="primary" :disabled="!fkName.trim() || tooLong" @click="confirm">{{ $t('common:accept') }}</el-button>
    </template>
  </el-dialog>
</template>

<style scoped>
.drd { display: flex; flex-direction: column; gap: 10px; }
.drd-path { margin: 0; display: flex; flex-wrap: wrap; align-items: baseline; gap: 6px; font-size: 12.5px; }
.drd-path code { color: var(--nm-syn-var); word-break: break-all; }
.drd-arrow { color: var(--nm-text-muted); }
.drd-rules { display: grid; grid-template-columns: 1fr 1fr; gap: 12px; }
.drd-rules :deep(.el-select) { width: 100%; }
.drd-error { margin-top: 4px; font-size: 12px; line-height: 1.4; color: var(--nm-danger, #f14c4c); }
</style>
