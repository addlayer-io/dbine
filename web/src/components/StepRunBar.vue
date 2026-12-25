<script setup lang="ts">
// "Ejecutar paso a paso" (composables/stepRun.ts): where the run is and what
// to do next, between the toolbar and the editor. The statement itself is
// highlighted in the editor; its results go to the results pane as a whole
// run's do.
import { computed } from 'vue';
import type { StepState } from '../composables/stepRun';

const props = defineProps<{
  state: StepState;
  /** Another run of the tab, or its connection, is under way: wait. */
  busy?: boolean;
  /** The keys that run the next statement ("⌘⌥↵"), for the tooltip. */
  nextKey?: string;
}>();
const emit = defineEmits<{ next: []; skip: []; rest: []; stop: [] }>();

const current = computed(() => Math.min(props.state.index + 1, props.state.units.length));
const total = computed(() => props.state.units.length);
const line = computed(() => props.state.units[props.state.index]?.line ?? null);
const running = computed(() => props.state.status === 'running');
const wait = computed(() => running.value || props.busy);
const failed = computed(() => props.state.status === 'failed');
</script>

<template>
  <div class="srb" :class="{ err: failed }" role="toolbar" :aria-label="$t('query:step.label')">
    <el-icon v-if="failed" class="srb-ic"><ei-circle-close /></el-icon>
    <el-icon v-else-if="running" class="srb-ic is-loading"><ei-loading /></el-icon>
    <el-icon v-else class="srb-ic"><ei-video-play /></el-icon>
    <span class="srb-what" :title="failed && state.error ? state.error : undefined">
      <strong>{{ $t('query:step.title') }}</strong>
      <span class="srb-sep">·</span>
      <template v-if="failed">{{ $t('query:step.failed', { current, total }) }}</template>
      <template v-else-if="running">{{ $t('query:step.running', { current, total }) }}</template>
      <template v-else>{{ $t('query:step.at', { current, total }) }}</template>
      <span v-if="line" class="nm-muted">&nbsp;({{ $t('query:step.line', { line }) }})</span>
    </span>
    <div class="nm-spacer" />
    <el-tooltip :content="nextKey ? `${$t(failed ? 'query:step.retryTip' : 'query:step.nextTip')} (${nextKey})` : $t(failed ? 'query:step.retryTip' : 'query:step.nextTip')" placement="bottom" :show-after="300">
      <el-button size="small" type="primary" :disabled="wait" @click="emit('next')">
        <el-icon><ei-refresh-right v-if="failed" /><ei-video-play v-else /></el-icon>&nbsp;{{ $t(failed ? 'query:step.retry' : 'query:step.next') }}
      </el-button>
    </el-tooltip>
    <el-tooltip :content="$t('query:step.skipTip')" placement="bottom" :show-after="300">
      <el-button size="small" :disabled="wait" @click="emit('skip')">
        <el-icon><ei-right /></el-icon>&nbsp;{{ $t('query:step.skip') }}
      </el-button>
    </el-tooltip>
    <el-tooltip v-if="!failed" :content="$t('query:step.restTip')" placement="bottom" :show-after="300">
      <el-button size="small" :disabled="wait" @click="emit('rest')">
        <el-icon><ei-d-arrow-right /></el-icon>&nbsp;{{ $t('query:step.rest') }}
      </el-button>
    </el-tooltip>
    <el-tooltip :content="$t('query:step.stopTip')" placement="bottom" :show-after="300">
      <el-button size="small" @click="emit('stop')">
        <el-icon><ei-close /></el-icon>&nbsp;{{ $t('query:step.stop') }}
      </el-button>
    </el-tooltip>
  </div>
</template>

<style scoped>
.srb {
  display: flex; align-items: center; gap: 6px; flex-shrink: 0; padding: 4px 10px; font-size: 12px; color: var(--nm-text);
  border-bottom: 1px solid color-mix(in srgb, var(--ide-focus) 40%, transparent); background: color-mix(in srgb, var(--ide-focus) 10%, transparent);
}
.srb .el-button + .el-button { margin-left: 0; }
.srb-ic { color: var(--ide-focus); }
.srb.err { border-bottom-color: color-mix(in srgb, var(--nm-danger) 45%, transparent); background: color-mix(in srgb, var(--nm-danger) 12%, transparent); }
.srb.err .srb-ic { color: var(--nm-danger); }
.srb-what { min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.srb-sep { margin: 0 6px; opacity: 0.6; }
</style>
