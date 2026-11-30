<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import type { Cell, ResultColumn } from '../api/types';
import { locale } from '../i18n';
import { compareSearches, searchStats } from '../composables/searchStats';
import { keepResults, previousResults, type SearchResultIds, type SearchRun } from '../composables/vectorSearchRuns';

// The strip over a vector search's result: how many came back, the spread
// of the scores, how clearly the first one wins, the query vector's norm,
// and the comparison with the previous search over the same column (which
// results both found, how their rank moved, what only one found).

const props = defineProps<{
  run: SearchRun;
  columns: ResultColumn[];
  rows: Cell[][];
  /** Columns that identify a row (the table's key); empty: every column
   *  but the vectors and the score. */
  keyColumns: string[];
  /** How long the search took (the run's time), when known. */
  timeMs?: number | null;
}>();

const num = (v: Cell | undefined): number | null => {
  const n = typeof v === 'number' ? v : typeof v === 'string' && v.trim() !== '' ? Number(v) : NaN;
  return Number.isFinite(n) ? n : null;
};
const fmt = (n: number | null | undefined) =>
  n == null ? '—' : n.toLocaleString(locale(), { maximumSignificantDigits: 4 });

const scoreIdx = computed(() => props.columns.findIndex((c) => c.name === props.run.scoreColumn));
const scores = computed(() => (scoreIdx.value < 0 ? [] : props.rows.map((r) => num(r[scoreIdx.value]))));
const stats = computed(() => searchStats(scores.value, props.run.k, props.timeMs ?? null, props.run.vector));

const idColumns = computed(() => {
  const byName = props.keyColumns.map((k) => props.columns.findIndex((c) => c.name === k)).filter((i) => i >= 0);
  if (byName.length) return byName;
  return props.columns.map((c, i) => (c.vector || i === scoreIdx.value ? -1 : i)).filter((i) => i >= 0);
});
const current = computed<SearchResultIds>(() => ({
  label: props.run.label,
  ids: props.rows.map((r) => JSON.stringify(idColumns.value.map((i) => r[i] ?? null))),
  scores: scores.value,
}));
/** A row's id as the user reads it (the key's values). */
const shown = (id: string) => (JSON.parse(id) as Cell[]).map((v) => (v == null ? 'NULL' : String(v))).join(', ');

const previous = computed(() => previousResults(props.run, current.value));
watch(current, (c) => keepResults(props.run, c), { immediate: true });
const diff = computed(() => (previous.value ? compareSearches(previous.value, current.value) : null));
const comparing = ref(false);
</script>

<template>
  <div class="vss">
    <div class="vss-line">
      <span class="vss-title">{{ $t('vectors:search.stats.title') }}</span>
      <span>{{ $t('vectors:search.stats.returned', { returned: stats.returned, k: stats.requested }) }}</span>
      <span v-if="stats.timeMs != null">{{ $t('vectors:search.stats.time', { ms: fmt(stats.timeMs) }) }}</span>
      <template v-if="stats.score">
        <span>{{ $t(run.hybrid ? 'vectors:search.stats.fused' : run.higherIsCloser ? 'vectors:search.stats.similarity' : 'vectors:search.stats.distance') }}:
          {{ $t('vectors:search.stats.spread', { min: fmt(stats.score.min), max: fmt(stats.score.max), avg: fmt(stats.score.avg), median: fmt(stats.score.median) }) }}</span>
        <span v-if="stats.gap12 != null" :title="$t('vectors:search.stats.gapHint')">{{ $t('vectors:search.stats.gap', { gap: fmt(stats.gap12) }) }}</span>
      </template>
      <span v-if="stats.query">
        {{ $t('vectors:search.stats.query', { dims: stats.query.dims, norm: fmt(stats.query.norm) }) }}
        · {{ $t(stats.query.normalized ? 'vectors:search.stats.normalized' : 'vectors:search.stats.notNormalized') }}
      </span>
      <span style="flex: 1" />
      <el-button v-if="previous" size="small" text @click="comparing = !comparing">
        {{ $t(comparing ? 'vectors:search.compare.hide' : 'vectors:search.compare.show', { label: previous.label }) }}
      </el-button>
    </div>
    <div v-if="comparing && diff && previous" class="vss-compare">
      <div>{{ $t('vectors:search.compare.overlap', { n: diff.overlap, a: previous.ids.length, b: current.ids.length, pct: fmt(diff.overlapPctB) }) }}</div>
      <table v-if="diff.shared.length" class="vss-table">
        <thead>
          <tr><th>{{ $t('vectors:search.compare.row') }}</th><th>{{ previous.label }}</th><th>{{ run.label }}</th></tr>
        </thead>
        <tbody>
          <tr v-for="s in diff.shared" :key="s.id">
            <td class="nm-selectable">{{ shown(s.id) }}</td>
            <td>#{{ s.a }}</td>
            <td>#{{ s.b }}<span v-if="s.b !== s.a" :class="s.b < s.a ? 'vss-up' : 'vss-down'"> {{ s.b < s.a ? '▲' : '▼' }}{{ Math.abs(s.a - s.b) }}</span></td>
          </tr>
        </tbody>
      </table>
      <div v-if="diff.onlyA.length">{{ $t('vectors:search.compare.onlyPrevious', { n: diff.onlyA.length, rows: diff.onlyA.slice(0, 10).map(shown).join(' · ') }) }}</div>
      <div v-if="diff.onlyB.length">{{ $t('vectors:search.compare.onlyThis', { n: diff.onlyB.length, rows: diff.onlyB.slice(0, 10).map(shown).join(' · ') }) }}</div>
    </div>
  </div>
</template>

<style scoped lang="scss">
.vss { padding: 4px 8px; border-bottom: 1px solid var(--nm-border); font-size: 12px; color: var(--nm-text-dim); }
.vss-line { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 14px; }
.vss-title { font-weight: 600; color: var(--nm-text-strong); }
.vss-compare { margin-top: 6px; display: flex; flex-direction: column; gap: 4px; color: var(--nm-text); }
.vss-table { border-collapse: collapse; font-size: 12px; }
.vss-table th, .vss-table td { padding: 2px 10px 2px 0; text-align: left; }
.vss-table th { color: var(--nm-text-dim); font-weight: 500; }
.vss-up { color: var(--nm-success, #3a9d5d); }
.vss-down { color: var(--nm-danger); }
</style>
