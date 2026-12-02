<script setup lang="ts">
// The thin bar under a running time measured against its estimate (the
// editor's clock, a running job or task). Its text says the same, so the
// bar is hidden from screen readers.
defineProps<{
  /** 0 to 1; null: the bar is empty. */
  fraction: number | null;
  /** Past the estimate: full, in the warning color. */
  over?: boolean;
}>();
</script>

<template>
  <span class="eta-bar" :class="{ over }" aria-hidden="true">
    <i :style="{ width: `${Math.round(Math.min(1, Math.max(0, fraction ?? 0)) * 100)}%` }" />
  </span>
</template>

<style scoped>
.eta-bar { display: block; height: 2px; border-radius: 1px; overflow: hidden; background: var(--nm-border-soft); }
.eta-bar i { display: block; height: 100%; background: var(--nm-info); transition: width .3s linear; }
.eta-bar.over i { background: var(--nm-warning); }
</style>
