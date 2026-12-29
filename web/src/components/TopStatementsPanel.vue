<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { api, errorMessage } from '../api/client';
import { topStatementsApi, type StatementPlan, type WaitCategory, type TopOrder, type TopStatement, type TopView, type UsedPlan } from '../api/topStatements';
import { newQuery } from '../composables/actions';
import { vKeyActivate } from '../composables/keyActivate';
import { locale } from '../i18n';
import { tb } from '../i18n/backend';
import { useConnectionsStore } from '../stores/connections';
import { useTabsStore } from '../stores/tabs';
import PlanView from './PlanView.vue';

// The Monitor's "Consultas costosas" (docs/top-queries.md). It reads when it
// opens, when a filter changes and every five minutes while it shows: each
// read is also the snapshot later periods are measured from. The selected
// statement opens next to the list: waits, the plans it ran with, its text.

const props = defineProps<{
  connectionId: string;
  /** Read now (the tab and this view are showing, not paused). */
  polling: boolean;
}>();
const emit = defineEmits<{ loading: [busy: boolean]; polled: [at: number] }>();
const { t } = useTranslation();
const conns = useConnectionsStore();

const EVERY = 5 * 60_000;
const HOUR = 3_600_000;
const PERIODS = { hour: HOUR, day: 24 * HOUR, week: 7 * 24 * HOUR, month: 30 * 24 * HOUR, all: null } as const;
type Period = keyof typeof PERIODS;
const ORDERS: TopOrder[] = ['total', 'mean', 'cpu', 'reads', 'runs'];

const period = ref<Period>('day');
const order = ref<TopOrder>('total');
const database = ref(conns.byId(props.connectionId)?.config.database ?? '');
const databases = ref<string[]>([]);
const onlyWorse = ref(false);
/** Also those that only read the server's catalog: DBine's own, and other tools'. */
const showCatalog = ref(false);
const search = ref('');

const view = ref<TopView | null>(null);
const error = ref<string | null>(null);
/** The last read asked for: an older one that ends later is dropped. */
let asked = 0;

async function refresh() {
  const n = ++asked;
  emit('loading', true);
  try {
    const v = await topStatementsApi.list(props.connectionId, database.value, PERIODS[period.value], order.value, !showCatalog.value);
    if (n !== asked) return;
    view.value = v;
    error.value = null;
    emit('polled', Date.now());
  } catch (e) {
    if (n === asked) error.value = errorMessage(e);
  } finally {
    if (n === asked) emit('loading', false);
  }
}

/**
 * Repeating the read is what builds DBine's own periods. An engine that keeps
 * them is read again only when asked: some bill every read.
 */
const onDemand = () => !error.value && !!view.value?.support.window;

let timer: ReturnType<typeof setInterval> | undefined;
watch(
  () => props.polling,
  async (polling) => {
    clearInterval(timer);
    if (!polling) return;
    if (!onDemand()) refresh();
    timer = setInterval(() => { if (!onDemand()) refresh(); }, EVERY);
    if (!databases.value.length) databases.value = await api.listDatabases(props.connectionId).catch(() => []);
  },
  { immediate: true },
);
watch([period, order, database, showCatalog], () => refresh());
onUnmounted(() => {
  asked++;
  clearInterval(timer);
});

// -- the list ------------------------------------------------------------------------------

const all = computed(() => view.value?.statements ?? []);
const total = computed(() => all.value.reduce((n, s) => n + s.total_ms, 0));
const anyWorse = computed(() => all.value.some((s) => s.worse));
const rows = computed(() => {
  const q = search.value.trim().toLowerCase();
  return all.value.filter((s) => (!onlyWorse.value || s.worse) && (!q || s.text.toLowerCase().includes(q) || s.id === q));
});
const mean = (s: { total_ms: number; runs: number }) => s.total_ms / Math.max(1, s.runs);
const reads = (s: TopStatement) => s.logical_reads ?? s.rows_examined;

type Col = 'share' | 'runs' | 'total' | 'mean' | 'p95' | 'max' | 'cpu' | 'reads' | 'diskReads' | 'examined' | 'rows' | 'last' | 'database';
const VALUE: Record<Col, (s: TopStatement) => number | string | null> = {
  share: (s) => (total.value ? s.total_ms / total.value : null),
  runs: (s) => s.runs,
  total: (s) => s.total_ms,
  mean,
  p95: (s) => s.p95_ms,
  max: (s) => s.max_ms,
  cpu: (s) => s.cpu_ms,
  reads: (s) => s.logical_reads,
  diskReads: (s) => s.physical_reads,
  examined: (s) => s.rows_examined,
  rows: (s) => s.rows,
  last: (s) => s.last_run,
  database: (s) => s.database,
};
const COLUMNS = Object.keys(VALUE) as Col[];
/** The columns some row fills: an engine that doesn't report CPU shows none. */
const columns = computed(() => COLUMNS.filter((c) => (c !== 'database' || !database.value) && all.value.some((s) => VALUE[c](s) !== null)));

function count(v: number): string {
  return v.toLocaleString(locale(), { notation: v >= 1e6 ? 'compact' : 'standard', maximumFractionDigits: v % 1 && v < 100 ? 1 : 0 });
}
function ms(v: number): string {
  if (v < 1000) return `${v.toLocaleString(locale(), { maximumFractionDigits: v < 10 ? 2 : v < 100 ? 1 : 0 })} ms`;
  const s = v / 1000;
  if (s < 60) return t('monitor:duration.s', { s: s.toLocaleString(locale(), { maximumFractionDigits: s < 10 ? 1 : 0 }) });
  const d = Math.floor(s / 86400), h = Math.floor((s % 86400) / 3600), m = Math.floor((s % 3600) / 60);
  return d ? t('monitor:duration.dh', { d, h }) : h ? t('monitor:duration.hm', { h, m }) : t('monitor:duration.ms', { m, s: Math.floor(s % 60) });
}
const when = (v: number) => new Date(v).toLocaleString(locale(), { dateStyle: 'short', timeStyle: 'short' });
function cell(s: TopStatement, c: Col): string {
  const v = VALUE[c](s);
  if (v === null) return '';
  if (typeof v === 'string') return v;
  if (c === 'share') return `${(v * 100).toLocaleString(locale(), { maximumFractionDigits: 1 })} %`;
  if (c === 'last') return when(v);
  return c === 'total' || c === 'mean' || c === 'p95' || c === 'max' || c === 'cpu' ? ms(v) : count(v);
}
const oneLine = (sql: string) => sql.replace(/\s+/g, ' ').slice(0, 300);

/** What the mark's tooltip and the detail say. */
function worseLines(s: TopStatement): string[] {
  if (!s.worse) return [];
  const out = [t('topStatements:worseTime', { before: ms(s.worse.mean_ms), now: ms(mean(s)) })];
  const r = reads(s);
  if (s.worse.reads !== null && r !== null) {
    out.push(t('topStatements:worseReads', { before: count(s.worse.reads), now: count(r / Math.max(1, s.runs)) }));
  }
  if (s.worse.plan_changed) out.push(t('topStatements:worsePlanNote'));
  return out;
}

// -- the selected statement ----------------------------------------------------------------

const keyOf = (s: TopStatement) => `${s.id}\u001f${s.database ?? ''}`;
const selectedKey = ref<string | null>(null);
const selected = computed(() => all.value.find((s) => keyOf(s) === selectedKey.value) ?? null);
/** One line per category: an engine can have several waits of the same one. */
const waits = computed(() => {
  const by = new Map<string, { category: WaitCategory; ms: number; names: string[] }>();
  for (const w of selected.value?.waits ?? []) {
    const x = by.get(w.category) ?? { category: w.category, ms: 0, names: [] };
    x.ms += w.ms;
    x.names.push(w.name);
    by.set(w.category, x);
  }
  return [...by.values()].sort((a, b) => b.ms - a.ms);
});
const waitTotal = computed(() => (selected.value?.waits ?? []).reduce((n, w) => n + w.ms, 0));

function onKey(e: KeyboardEvent) {
  if (e.key === 'Escape' && selectedKey.value) {
    selectedKey.value = null;
    e.preventDefault();
    return;
  }
  if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp' || !rows.value.length) return;
  const i = rows.value.findIndex((s) => keyOf(s) === selectedKey.value);
  selectedKey.value = keyOf(rows.value[e.key === 'ArrowDown' ? Math.min(rows.value.length - 1, i + 1) : Math.max(0, i - 1)]);
  e.preventDefault();
  requestAnimationFrame(() => document.querySelector('.ts-table tr.sel')?.scrollIntoView({ block: 'nearest' }));
}

const plan = ref<StatementPlan | null>(null);
const planOpen = ref(false);
const planBusy = ref<string | null>(null);
const planOf = ref<{ s: TopStatement; id: string | null } | null>(null);
async function openPlan(s: TopStatement, p: UsedPlan | null) {
  planBusy.value = p?.id ?? '';
  try {
    plan.value = await topStatementsApi.plan(props.connectionId, { statement: s.id, database: s.database, plan: p?.id ?? null });
    planOf.value = { s, id: p?.id ?? null };
    planOpen.value = true;
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    planBusy.value = null;
  }
}
/** The script goes to the editor; the user runs it. */
async function openScript(s: TopStatement, p: UsedPlan) {
  try {
    const sql = await topStatementsApi.script(props.connectionId, { statement: s.id, database: s.database, plan: p.id }, !p.forced);
    await newQuery(props.connectionId, s.database ?? '', sql, t('topStatements:scriptName'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

/** Its values were replaced by markers, so the Optimizer can't plan it. */
const hasMarkers = (sql: string) => /\?|\$\d|[:@]\w/.test(sql.replace(/'[^']*'/g, ''));
function analyze(s: TopStatement) {
  useTabsStore().openOptimizer(props.connectionId, s.database ?? '', s.text, null, 0, s.text.length);
}
async function openInQuery(s: TopStatement) {
  await newQuery(props.connectionId, s.database ?? '', s.text, t('topStatements:queryName'));
}
async function copySql(s: TopStatement) {
  await navigator.clipboard.writeText(s.text);
  ElMessage.success(t('processes:copied'));
}

defineExpose({ refresh });
</script>

<template>
  <section class="ts">
    <div class="ts-bar">
      <el-select v-model="period" size="small" :aria-label="$t('topStatements:period')" style="width: 200px">
        <el-option v-for="(_, p) in PERIODS" :key="p" :label="$t(`topStatements:periods.${p}`)" :value="p" />
      </el-select>
      <el-select v-model="database" size="small" filterable :aria-label="$t('topStatements:col.database')" style="width: 170px">
        <el-option :label="$t('topStatements:wholeServer')" value="" />
        <el-option v-for="d in databases" :key="d" :label="d" :value="d" />
      </el-select>
      <label class="ts-order">
        <span>{{ $t('topStatements:order') }}</span>
        <el-select v-model="order" size="small" style="width: 130px">
          <el-option v-for="o in ORDERS" :key="o" :label="$t(`topStatements:orders.${o}`)" :value="o" />
        </el-select>
      </label>
      <el-checkbox v-if="view?.compared" v-model="onlyWorse" size="small" :disabled="!anyWorse && !onlyWorse">{{ $t('topStatements:onlyWorse') }}</el-checkbox>
      <el-checkbox v-if="view?.hidden || showCatalog" v-model="showCatalog" size="small" :title="$t('topStatements:showCatalogHint')">
        {{ view?.hidden && !showCatalog ? $t('topStatements:showCatalogOf', { n: view.hidden }) : $t('topStatements:showCatalog') }}
      </el-checkbox>
      <div class="ts-spacer" />
      <span v-if="view?.from" class="ts-covers">{{ $t('topStatements:covers', { source: view.source, from: when(view.from) }) }}</span>
      <el-input v-model="search" size="small" :placeholder="$t('monitor:filter')" clearable style="width: 180px">
        <template #prefix><el-icon><ei-search /></el-icon></template>
      </el-input>
    </div>

    <el-alert v-if="error" type="error" :title="error" :closable="false" show-icon class="ts-alert" />
    <template v-if="view">
      <el-alert v-for="n in view.notes" :key="n" type="warning" :title="tb(n)" :closable="false" show-icon class="ts-alert" />
      <el-alert v-if="view.totals && all.length" type="info" :title="$t('topStatements:totals')" :closable="false" show-icon class="ts-alert" />
      <el-alert v-if="!view.saved && !view.support.window && all.length" type="info" :title="$t('topStatements:notSaved')" :closable="false" show-icon class="ts-alert" />
    </template>
    <div v-if="!view && !error" class="ts-empty"><el-icon class="is-loading" :size="22"><ei-loading /></el-icon></div>

    <div v-if="view" class="ts-body">
      <div class="ts-wrap" tabindex="0" @keydown="onKey">
        <table class="ts-table">
          <thead>
            <tr>
              <th>{{ $t('topStatements:col.sql') }}</th>
              <th v-for="c in columns" :key="c" :class="{ num: c !== 'database' }">{{ $t(`topStatements:col.${c}`) }}</th>
            </tr>
          </thead>
          <tbody>
            <tr
              v-for="s in rows" :key="keyOf(s)" v-key-activate.native :class="{ sel: keyOf(s) === selectedKey }"
              @click="selectedKey = selectedKey === keyOf(s) ? null : keyOf(s)"
            >
              <td class="sql" :title="s.text.slice(0, 2000)">
                <span v-if="s.worse" class="ts-worse" :title="worseLines(s).join('\n')">{{ $t(s.worse.plan_changed ? 'topStatements:worsePlan' : 'topStatements:worse') }}</span>
                {{ oneLine(s.text) }}
              </td>
              <td v-for="c in columns" :key="c" :class="{ num: c !== 'database', share: c === 'share' }">
                <span v-if="c === 'share'" class="ts-bar-fill" :style="{ width: `${(VALUE.share(s) as number) * 100}%` }" />
                <span>{{ cell(s, c) }}</span>
              </td>
            </tr>
            <tr v-if="!rows.length">
              <td :colspan="columns.length + 1" class="nm-muted">{{ all.length ? $t(onlyWorse && !search ? 'topStatements:noneWorse' : 'monitor:noMatch') : $t('topStatements:none') }}</td>
            </tr>
          </tbody>
        </table>
      </div>

      <aside v-if="selected" class="ts-detail" @keydown="onKey">
        <div class="ts-actions">
          <el-button v-if="!hasMarkers(selected.text)" size="small" type="primary" plain :title="$t('processes:analyzeTip')" @click="analyze(selected)">{{ $t('processes:analyze') }}</el-button>
          <el-button size="small" @click="openInQuery(selected)">{{ $t('processes:openInQuery') }}</el-button>
          <el-button size="small" @click="copySql(selected)">{{ $t('processes:copy') }}</el-button>
          <el-button v-if="view.support.plans && !selected.plans.length" size="small" :loading="planBusy === ''" @click="openPlan(selected, null)">{{ $t('topStatements:estimatePlan') }}</el-button>
          <div class="ts-spacer" />
          <el-button size="small" text :aria-label="$t('common:close')" :title="$t('common:close')" @click="selectedKey = null"><el-icon><ei-close /></el-icon></el-button>
        </div>

        <div v-if="selected.worse" class="ts-worse-box">
          <strong>{{ $t(selected.worse.plan_changed ? 'topStatements:worsePlan' : 'topStatements:worse') }}</strong>
          <p v-for="l in worseLines(selected)" :key="l">{{ l }}</p>
        </div>

        <dl class="ts-facts">
          <template v-for="c in columns" :key="c">
            <template v-if="cell(selected, c)"><dt>{{ $t(`topStatements:col.${c}`) }}</dt><dd>{{ cell(selected, c) }}</dd></template>
          </template>
        </dl>

        <template v-if="waits.length">
          <h4>{{ $t('topStatements:waits') }}</h4>
          <div class="ts-waits">
            <div v-for="w in waits" :key="w.category" class="ts-wait" :title="w.names.join(', ')">
              <span>{{ $t(`topStatements:wait.${w.category}`) }}</span>
              <span class="ts-track"><span :class="`w-${w.category}`" :style="{ width: `${(w.ms / waitTotal) * 100}%` }" /></span>
              <span class="num">{{ ms(w.ms) }}</span>
            </div>
          </div>
        </template>

        <template v-if="selected.plans.length">
          <h4>{{ $t('topStatements:plans') }}</h4>
          <div v-for="p in selected.plans" :key="p.id" class="ts-plan">
            <div>
              <strong>{{ $t('topStatements:plan', { id: p.id }) }}</strong>
              <span v-if="p.forced" class="ts-forced">{{ $t('topStatements:forced') }}</span>
              <div class="ts-plan-sub">
                {{ $t('topStatements:planRuns', { count: p.runs, runs: count(p.runs) }) }} · {{ ms(mean(p)) }}
                <template v-if="p.logical_reads !== null"> · {{ $t('topStatements:planReads', { reads: count(p.logical_reads / Math.max(1, p.runs)) }) }}</template>
              </div>
            </div>
            <div class="ts-spacer" />
            <el-button v-if="view.support.plans" size="small" :loading="planBusy === p.id" @click="openPlan(selected, p)">{{ $t('topStatements:seePlan') }}</el-button>
            <el-button v-if="view.support.force_plan" size="small" :title="$t(p.forced ? 'topStatements:releaseTip' : 'topStatements:forceTip')" @click="openScript(selected, p)">{{ $t(p.forced ? 'topStatements:release' : 'topStatements:force') }}</el-button>
          </div>
        </template>

        <pre class="ts-sql nm-selectable">{{ selected.text }}</pre>
      </aside>
    </div>

    <el-dialog v-model="planOpen" :title="planOf?.id ? $t('topStatements:plan', { id: planOf.id }) : $t('topStatements:estimatePlan')" width="92%" top="4vh" append-to-body destroy-on-close class="ts-plan-dialog">
      <template v-if="plan">
        <el-alert v-if="plan.estimated_now" type="info" :title="$t('topStatements:estimatedNow')" :closable="false" show-icon class="ts-alert" />
        <div v-if="plan.compiled_params.length" class="ts-params">
          <span>{{ $t('topStatements:compiledFor') }}</span>
          <code v-for="p in plan.compiled_params" :key="p.name" :title="p.data_type ?? ''" class="nm-selectable">{{ p.name }} = {{ p.value }}</code>
        </div>
        <div class="ts-plan-body"><PlanView :plans="[plan.plan]" :context="{ connectionId, database: planOf?.s.database ?? '' }" /></div>
      </template>
    </el-dialog>
  </section>
</template>

<style scoped>
.ts { display: flex; flex-direction: column; flex: 1; min-height: 0; border: 1px solid var(--nm-border-soft); border-radius: 4px; }
.ts-bar {
  display: flex; align-items: center; flex-wrap: wrap; gap: 8px 12px; padding: 6px 8px;
  border-bottom: 1px solid var(--nm-border-soft); background: var(--nm-bg-elev);
}
.ts-bar .el-checkbox { margin-right: 0; }
.ts-order { display: flex; align-items: center; gap: 6px; font-size: 12px; color: var(--nm-text-dim); }
.ts-spacer { flex: 1; }
.ts-covers { font-size: 11.5px; color: var(--nm-text-dim); }
.ts-alert { margin: 8px 8px 0; width: auto; }
.ts-empty { display: flex; justify-content: center; padding: 40px; color: var(--nm-text-dim); }
.ts-body { display: flex; flex: 1; min-height: 240px; }
.ts-wrap { flex: 1; min-width: 0; overflow: auto; outline: none; }
.ts-table { width: 100%; border-collapse: collapse; font-size: 12px; }
.ts-table th {
  position: sticky; top: 0; z-index: 1; text-align: left; font-weight: 600; padding: 5px 10px; white-space: nowrap;
  background: var(--nm-bg-elev); color: var(--nm-text-dim); border-bottom: 1px solid var(--nm-border);
}
.ts-table td {
  position: relative; padding: 4px 10px; border-bottom: 1px solid var(--nm-border-soft); color: var(--nm-text);
  white-space: nowrap; font-variant-numeric: tabular-nums;
}
.ts-table .num { text-align: right; }
.ts-table td.sql { min-width: 240px; max-width: 420px; overflow: hidden; text-overflow: ellipsis; font-family: var(--nm-mono); }
.ts-table td.share { min-width: 80px; }
.ts-table td.share > span:last-child { position: relative; }
.ts-bar-fill { position: absolute; left: 0; top: 3px; bottom: 3px; max-width: 100%; background: color-mix(in srgb, var(--nm-accent) 22%, transparent); }
.ts-table tbody tr { cursor: pointer; }
.ts-table tbody tr:hover td { background: var(--ide-hover); }
.ts-table tr.sel td { background: color-mix(in srgb, var(--nm-accent) 18%, transparent); }
.ts-worse {
  margin-right: 6px; padding: 0 6px; border-radius: 8px; font-family: var(--nm-font, inherit); font-size: 10.5px;
  background: color-mix(in srgb, var(--nm-warning) 30%, transparent); color: var(--nm-text-strong);
}
.ts-detail {
  flex: none; width: clamp(320px, 42%, 560px); display: flex; flex-direction: column; min-height: 0; overflow: auto;
  border-left: 1px solid var(--nm-border); padding: 8px 10px 10px; background: var(--nm-bg-elev);
}
.ts-detail h4 { margin: 12px 0 4px; font-size: 12px; color: var(--nm-text-strong); }
.ts-actions { display: flex; flex-wrap: wrap; gap: 6px; }
.ts-actions .el-button, .ts-plan .el-button { margin: 0; }
.ts-worse-box {
  margin-top: 8px; padding: 6px 10px; border-radius: 3px; font-size: 12px; color: var(--nm-text);
  background: color-mix(in srgb, var(--nm-warning) 12%, transparent);
}
.ts-worse-box p { margin: 2px 0 0; }
.ts-facts { display: grid; grid-template-columns: auto 1fr auto 1fr; gap: 2px 10px; margin: 8px 0 0; font-size: 12px; }
.ts-facts dt { color: var(--nm-text-dim); }
.ts-facts dd { margin: 0; color: var(--nm-text); font-variant-numeric: tabular-nums; }
.ts-waits { display: flex; flex-direction: column; gap: 4px; font-size: 12px; }
.ts-wait { display: grid; grid-template-columns: 120px 1fr 80px; align-items: center; gap: 8px; }
.ts-wait .num { text-align: right; font-variant-numeric: tabular-nums; }
.ts-track { height: 8px; border-radius: 2px; background: var(--nm-border-soft); overflow: hidden; }
.ts-track > span { display: block; height: 100%; min-width: 2px; background: var(--nm-accent); }
.ts-track > .w-lock { background: var(--nm-danger, #d9534f); }
.ts-track > .w-disk, .ts-track > .w-log { background: var(--nm-warning); }
.ts-plan { display: flex; align-items: center; gap: 6px; padding: 5px 0; border-bottom: 1px solid var(--nm-border-soft); font-size: 12px; }
.ts-plan strong { color: var(--nm-text-strong); overflow-wrap: anywhere; }
.ts-plan-sub { color: var(--nm-text-dim); font-variant-numeric: tabular-nums; }
.ts-forced { margin-left: 6px; padding: 0 6px; border-radius: 8px; font-size: 10.5px; background: color-mix(in srgb, var(--nm-accent) 25%, transparent); }
.ts-sql {
  flex: 1 0 auto; margin: 12px 0 0; padding: 8px 10px; min-height: 80px; white-space: pre-wrap; word-break: break-word;
  font-family: var(--nm-mono); font-size: 12px; color: var(--nm-text); background: var(--nm-bg);
  border: 1px solid var(--nm-border-soft); border-radius: 3px;
}
.ts-params { display: flex; flex-wrap: wrap; gap: 6px 10px; margin: 8px; font-size: 12px; color: var(--nm-text-dim); }
.ts-params code { padding: 0 6px; border-radius: 3px; background: var(--nm-bg-elev); color: var(--nm-text); }
.ts-plan-body { height: 74vh; min-height: 0; display: flex; flex-direction: column; }
</style>
