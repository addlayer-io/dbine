<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { ArrowLeft, ArrowRight, DArrowLeft, DArrowRight } from '@element-plus/icons-vue';
import { locale } from '../i18n';
import { HEX_PAGE, hexPages, hexRows } from '../composables/cellValue';

// A binary value in hex (the value viewer's hex view): offset, sixteen bytes
// and their ASCII per row, one page of 4096 bytes at a time, so a 128 MiB
// value builds only the rows in view.

const props = defineProps<{ bytes: Uint8Array }>();

const page = ref(0);
const pages = computed(() => hexPages(props.bytes.length));
watch(() => props.bytes, () => { page.value = 0; });
const rows = computed(() => hexRows(props.bytes, page.value));
/** The page as the number input shows it (1-based). */
const pageNo = computed({
  get: () => page.value + 1,
  set: (n: number | undefined) => { page.value = Math.min(pages.value, Math.max(1, Math.round(n ?? 1))) - 1; },
});
const fmt = (n: number) => n.toLocaleString(locale());
const range = computed(() => {
  const total = props.bytes.length;
  const from = Math.min(total, page.value * HEX_PAGE);
  return { from: fmt(total ? from + 1 : 0), to: fmt(Math.min(total, from + HEX_PAGE)), total: fmt(total) };
});
</script>

<template>
  <div class="hv">
    <div class="hv-rows nm-selectable">
      <div v-for="r in rows" :key="r.offset" class="hv-row"><span class="hv-off">{{ r.offset }}</span><span class="hv-hex">{{ r.hex }}</span><span class="hv-asc">{{ r.ascii }}</span></div>
    </div>
    <div class="hv-pager">
      <el-button-group size="small">
        <el-button :icon="DArrowLeft" :disabled="page === 0" :title="$t('results:viewer.firstPage')" :aria-label="$t('results:viewer.firstPage')" @click="page = 0" />
        <el-button :icon="ArrowLeft" :disabled="page === 0" :title="$t('results:viewer.prevPage')" :aria-label="$t('results:viewer.prevPage')" @click="page--" />
      </el-button-group>
      <el-input-number v-model="pageNo" size="small" :min="1" :max="pages" :controls="false" class="hv-page" />
      <span class="hv-of">/ {{ fmt(pages) }}</span>
      <el-button-group size="small">
        <el-button :icon="ArrowRight" :disabled="page >= pages - 1" :title="$t('results:viewer.nextPage')" :aria-label="$t('results:viewer.nextPage')" @click="page++" />
        <el-button :icon="DArrowRight" :disabled="page >= pages - 1" :title="$t('results:viewer.lastPage')" :aria-label="$t('results:viewer.lastPage')" @click="page = pages - 1" />
      </el-button-group>
      <span class="hv-range">{{ $t('results:viewer.hexRange', range) }}</span>
    </div>
  </div>
</template>

<style scoped>
.hv-rows {
  max-height: 60vh;
  overflow: auto;
  padding: 8px 12px;
  font-family: var(--nm-mono);
  font-size: 12px;
  line-height: 18px;
  background: var(--ide-editor);
  border: 1px solid var(--nm-border-soft);
  white-space: pre;
}
.hv-row { display: flex; gap: 18px; }
.hv-off { color: var(--nm-text-dim); }
.hv-hex { min-width: 47ch; color: var(--nm-syn-number); }
.hv-asc { color: var(--nm-text); }
.hv-pager { display: flex; align-items: center; gap: 8px; margin-top: 8px; font-size: 12px; color: var(--nm-text-dim); }
.hv-page { width: 72px; }
.hv-range { margin-left: auto; font-variant-numeric: tabular-nums; }
</style>
