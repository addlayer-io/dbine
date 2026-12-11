<script setup lang="ts">
import { computed, onMounted, reactive, ref, watch } from 'vue';
import { ElMessage, ElMessageBox } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { isCompanyId } from '../stores/companyData';
import { loadSnapshots, settingsApi, updateSnapshots, type ConfigSnapshot, type ServerSettings } from '../api/settings';
import {
  changesFor, compare, display, toCsv, toHtml, type ConfigDiff, type ExportLabels, type Side, type SettingRow, type Status,
} from '../composables/configCompare';
import { newQuery } from '../composables/actions';
import { confirmBox } from '../composables/confirm';
import { saveTextFile } from '../composables/files';
import { commentMarkers } from '../composables/resultNames';
import { syncScriptText } from '../composables/syncScriptText';
import { tb } from '../i18n/backend';
import { useConnectionsStore } from '../stores/connections';
import type { ConfigCompareTab } from '../stores/tabs';

// "Comparar configuración" (docs/config-compare.md): two servers' settings,
// extensions and version, or a server and a snapshot kept encrypted. The
// script that makes one side like the other opens in a query tab; DBine
// never runs it. Nothing read here goes to localStorage.

const props = defineProps<{ tab: ConfigCompareTab }>();
const { t } = useTranslation();
const conns = useConnectionsStore();

interface SideState {
  type: 'live' | 'snapshot';
  connectionId: string;
  database: string;
  snapshotId: string;
  loading: boolean;
  error: string | null;
  settings: ServerSettings | null;
  /** What was read, by name: the results show it (not the pickers, which may change since). */
  label: string;
}
const blank = (connectionId = '', database = ''): SideState => ({
  type: 'live', connectionId, database, snapshotId: '', loading: false, error: null, settings: null, label: '',
});
const sides = reactive<Record<Side, SideState>>({ a: blank(props.tab.connectionId, props.tab.database), b: blank() });

// A side's connection: its default database (cleared, only the server's
// settings are read). Not when the sides swap: they keep their databases.
let swapping = false;
for (const s of ['a', 'b'] as Side[]) {
  watch(() => sides[s].connectionId, (id) => {
    if (!id || swapping) return;
    const live = conns.live[id];
    sides[s].database = live?.defaultDatabase ?? live?.databases[0] ?? '';
  }, { flush: 'sync' });
}

const snapshots = ref<ConfigSnapshot[]>([]);
const vault = ref(true);
// Read again when the list opens: another tab may have saved or deleted one.
async function refreshSnapshots() {
  try {
    const r = await loadSnapshots();
    vault.value = r.available;
    snapshots.value = r.list;
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
onMounted(refreshSnapshots);

const dbsOf = (id: string) => conns.live[id]?.databases ?? [];
const hasDatabases = (id: string) => !!conns.driverOf(id)?.databases_label || dbsOf(id).length > 0;
const engineName = (id: string) => conns.driverOf(id)?.name ?? '';
const supportsRead = (id: string) => !!conns.driverOf(id)?.capabilities?.server_settings;
const sideLabel = (s: Side) => {
  const x = sides[s];
  if (x.type === 'snapshot') return snapshots.value.find((n) => n.id === x.snapshotId)?.name ?? '';
  const name = conns.byId(x.connectionId)?.name ?? '';
  return x.database ? `${name} · ${x.database}` : name;
};

async function readSide(s: Side) {
  const x = sides[s];
  x.error = null;
  x.settings = null;
  if (x.type === 'snapshot') {
    const snap = snapshots.value.find((n) => n.id === x.snapshotId);
    x.settings = snap?.settings ?? null;
    x.label = sideLabel(s);
    return;
  }
  if (!x.connectionId) return;
  if (!(await conns.ensureConnected(x.connectionId))) return;
  if (!supportsRead(x.connectionId)) {
    x.error = t('configCompare:notSupported', { engine: engineName(x.connectionId) });
    return;
  }
  // Engines without databases: the connection's only one.
  if (!x.database && !conns.driverOf(x.connectionId)?.databases_label) x.database = dbsOf(x.connectionId)[0] ?? '';
  x.loading = true;
  try {
    x.settings = await settingsApi.read(x.connectionId, x.database);
    x.label = sideLabel(s);
  } catch (e) {
    x.error = errorMessage(e);
  } finally {
    x.loading = false;
  }
}

const ready = (s: Side) => (sides[s].type === 'live' ? !!sides[s].connectionId : !!sides[s].snapshotId);
const busy = computed(() => sides.a.loading || sides.b.loading);
async function run() {
  if (!ready('a') || !ready('b')) { ElMessage.warning(t('configCompare:pickBoth')); return; }
  await Promise.all([readSide('a'), readSide('b')]);
  selected.value = new Set(diff.value?.settings.filter(defaultPick).map((r) => r.key) ?? []);
  selectedExt.value = new Set(diff.value?.extensions.filter((r) => r.status !== 'same').map((r) => r.key) ?? []);
}
function swap() {
  const a = { ...sides.a };
  swapping = true;
  Object.assign(sides.a, sides.b);
  Object.assign(sides.b, a);
  swapping = false;
}

const diff = computed<ConfigDiff | null>(() =>
  sides.a.settings && sides.b.settings ? compare(sides.a.settings, sides.b.settings) : null);
// Each side by its name in the results; the same name twice gets (1) and (2).
const names = computed<Record<Side, string>>(() => {
  const { a, b } = { a: sides.a.label, b: sides.b.label };
  return a === b ? { a: `${a} (1)`, b: `${b} (2)` } : { a, b };
});
const statusText = (st: Status, key: 'status' | 'statusOne' = 'status') =>
  t(`configCompare:${key}.${st}`, { side: st === 'onlyB' ? names.value.b : names.value.a });

// -- Filters -----------------------------------------------------------------------------------
const search = ref('');
const showHost = ref(false);
const scope = ref<'all' | 'server' | 'database'>('all');
// "Iguales" starts off: the differences are what matters.
const statuses = reactive<Record<Status, boolean>>({ same: false, changed: true, onlyA: true, onlyB: true });
const STATUSES: Status[] = ['changed', 'onlyA', 'onlyB', 'same'];
const rows = computed<SettingRow[]>(() => {
  const d = diff.value;
  if (!d) return [];
  const q = search.value.trim().toLowerCase();
  return d.settings.filter((r) =>
    statuses[r.status]
    && (showHost.value || !r.hostSpecific)
    && (scope.value === 'all' || r.scope === scope.value)
    && (!q || r.name.toLowerCase().includes(q) || r.category.toLowerCase().includes(q)));
});
const extRows = computed(() => {
  const q = search.value.trim().toLowerCase();
  return (diff.value?.extensions ?? []).filter((r) => statuses[r.status] && (!q || r.name.toLowerCase().includes(q) || r.kind.toLowerCase().includes(q)));
});
const defaultPick = (r: SettingRow) => r.status !== 'same' && !r.readOnly && !r.sealed && !r.hostSpecific;

// -- Selection (what the script changes) --------------------------------------------------------
const selected = ref(new Set<string>());
const selectedExt = ref(new Set<string>());
function toggle(which: 'settings' | 'extensions', key: string, on: boolean) {
  const set = which === 'settings' ? selected : selectedExt;
  const next = new Set(set.value);
  if (on) next.add(key); else next.delete(key);
  set.value = next;
}
const selectable = (r: SettingRow) => r.status !== 'same' && !r.readOnly && !r.sealed;
const allOn = computed(() => rows.value.some(selectable) && rows.value.filter(selectable).every((r) => selected.value.has(r.key)));
function toggleAll(on: boolean) {
  const next = new Set(selected.value);
  for (const r of rows.value.filter(selectable)) { if (on) next.add(r.key); else next.delete(r.key); }
  selected.value = next;
}

// -- Script -------------------------------------------------------------------------------------
const scripting = ref(false);
function canScript(target: Side) {
  const x = sides[target];
  return x.type === 'live' && !!x.connectionId && !!conns.driverOf(x.connectionId)?.supports_settings_script;
}
async function script(target: Side) {
  const d = diff.value;
  if (!d) return;
  const x = sides[target];
  if (x.type !== 'live') { ElMessage.warning(t('configCompare:script.notLive')); return; }
  if (!canScript(target)) { ElMessage.warning(t('configCompare:script.notSupported', { engine: engineName(x.connectionId) })); return; }
  if (!selected.value.size && !selectedExt.value.size) { ElMessage.info(t('configCompare:script.noSelection')); return; }
  const { changes, skipped } = changesFor(d, target, selected.value, selectedExt.value, x.database || null);
  const notes = skipped.map((s) => `${s.name}: ${t(`configCompare:script.why.${s.why}`)}`);
  if (!changes.settings.length && !changes.extensions.length) {
    ElMessage.info(notes.length ? t('configCompare:script.skipped', { list: notes.join('; ') }) : t('configCompare:script.nothing'));
    return;
  }
  scripting.value = true;
  try {
    const s = await settingsApi.script(x.connectionId, changes);
    // The warnings stay in the script as comments: for what only a
    // configuration file, a flag or a console changes they're all there is.
    const warn = [...s.warnings.map(tb), ...(notes.length ? [t('configCompare:script.skipped', { list: notes.join('; ') })] : [])];
    if (!s.statements.length && !s.warnings.length) { ElMessage.info(t('configCompare:script.nothing')); return; }
    const driver = conns.driverOf(x.connectionId);
    // The engine's own line comment (`#` on Redis and etcd, `--` on SQL…).
    const comment = commentMarkers(driver?.language, driver?.dialect)[0] ?? (driver?.language === 'sql' ? '--' : '//');
    const text = syncScriptText(s.statements, warn, comment, t('designer:alter.nothingRuns'), driver?.script_separator || undefined);
    await newQuery(x.connectionId, x.database, text, t('configCompare:script.queryName'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    scripting.value = false;
  }
}

// -- Snapshots ----------------------------------------------------------------------------------
async function saveSnapshot(s: Side) {
  const x = sides[s];
  if (x.type !== 'live' || !x.settings || isCompanyId(x.connectionId)) return;
  if (!vault.value) { ElMessage.warning(t('configCompare:snapshot.noVault')); return; }
  const connection = conns.byId(x.connectionId)?.name ?? '';
  const date = new Date().toISOString().slice(0, 16).replace('T', ' ');
  let name: string;
  try {
    const r = await ElMessageBox.prompt(t('configCompare:snapshot.namePrompt'), t('configCompare:snapshot.save'), {
      inputValue: t('configCompare:snapshot.nameDefault', { connection: x.database ? `${connection} · ${x.database}` : connection, date }),
    });
    name = (r as { value: string }).value.trim();
  } catch {
    return;
  }
  if (!name) return;
  const snap: ConfigSnapshot = {
    id: crypto.randomUUID(), name, taken_at: new Date().toISOString(), connection_id: x.connectionId, connection,
    driver: conns.driverOf(x.connectionId)?.id ?? '', database: x.database, settings: x.settings,
  };
  try {
    const list = await updateSnapshots((now) => [snap, ...now]);
    if (!list) { vault.value = false; ElMessage.warning(t('configCompare:snapshot.noVault')); return; }
    snapshots.value = list;
    ElMessage.success(t('configCompare:snapshot.saved'));
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
async function deleteSnapshot(id: string) {
  const snap = snapshots.value.find((n) => n.id === id);
  if (!snap) return;
  try {
    await confirmBox(t('configCompare:source.deleteConfirm', { name: snap.name }), t('configCompare:source.deleteSnapshot'), { type: 'warning' });
  } catch {
    return;
  }
  try {
    const list = await updateSnapshots((now) => now.filter((n) => n.id !== id));
    if (!list) { vault.value = false; return; }
    snapshots.value = list;
    for (const s of ['a', 'b'] as Side[]) if (sides[s].snapshotId === id) { sides[s].snapshotId = ''; sides[s].settings = null; }
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

// -- Export -------------------------------------------------------------------------------------
function labels(): ExportLabels {
  return {
    title: t('configCompare:title'), yes: t('configCompare:yes'),
    extensions: t('configCompare:tabs.extensions'), version: t('configCompare:version'),
    columns: {
      scope: t('configCompare:col.scope'), name: t('configCompare:col.name'), a: names.value.a, b: names.value.b, status: t('configCompare:col.status'),
      default: t('configCompare:col.default'), source: t('configCompare:col.source'), restart: t('configCompare:col.restart'),
    },
    status: { same: statusText('same', 'statusOne'), changed: statusText('changed', 'statusOne'), onlyA: statusText('onlyA', 'statusOne'), onlyB: statusText('onlyB', 'statusOne') },
    scope: (x) => (x === 'server' || x === 'database' ? t(`configCompare:scope.${x}`) : x),
  };
}
async function exportAs(kind: 'html' | 'csv') {
  const d = diff.value;
  if (!d) return;
  const name = t('configCompare:export.fileName');
  if (kind === 'csv') await saveTextFile(toCsv(rows.value, labels()), `${name}.csv`, [{ name: 'CSV', extensions: ['csv'] }]);
  else await saveTextFile(toHtml(d, rows.value, extRows.value, labels()), `${name}.html`, [{ name: 'HTML', extensions: ['html'] }]);
}

const activeTab = ref<'settings' | 'extensions'>('settings');
const expanded = ref<string | null>(null);
const notesOf = (s: Side) => sides[s].settings?.notes ?? [];
const versionText = (s: Side) => {
  const x = sides[s].settings;
  return x ? (x.edition ? `${x.version} · ${x.edition}` : x.version) : '';
};
</script>

<template>
  <div class="cc">
    <div class="cc-bar">
      <template v-for="s in (['a', 'b'] as Side[])" :key="s">
        <div class="cc-side">
          <el-select v-model="sides[s].type" class="cc-type" size="small">
            <el-option :label="$t('configCompare:source.live')" value="live" />
            <el-option :label="$t('configCompare:source.snapshot')" value="snapshot" />
          </el-select>
          <template v-if="sides[s].type === 'live'">
            <el-select v-model="sides[s].connectionId" class="cc-conn" size="small" filterable :placeholder="$t('configCompare:source.connection')">
              <el-option v-for="c in conns.list" :key="c.id" :label="c.name" :value="c.id" />
            </el-select>
            <el-select
              v-if="sides[s].connectionId && hasDatabases(sides[s].connectionId)" v-model="sides[s].database" class="cc-db" size="small" filterable clearable
              :placeholder="$t('configCompare:source.database')"
              @visible-change="(open: boolean) => open && conns.refreshDatabasesSoon(sides[s].connectionId)"
            >
              <el-option v-for="d in dbsOf(sides[s].connectionId)" :key="d" :label="d" :value="d" />
            </el-select>
          </template>
          <el-select
            v-else v-model="sides[s].snapshotId" class="cc-conn" size="small" filterable
            @visible-change="(open: boolean) => open && refreshSnapshots()"
            :placeholder="snapshots.length ? $t('configCompare:source.pickSnapshot') : $t('configCompare:source.noSnapshots')"
          >
            <el-option v-for="n in snapshots" :key="n.id" :label="n.name" :value="n.id">
              <span class="cc-snap">
                <span class="cc-snap-name">{{ n.name }}</span>
                <el-button :aria-label="$t('configCompare:source.deleteSnapshot')" size="small" text circle @click.stop="deleteSnapshot(n.id)"><el-icon><ei-delete /></el-icon></el-button>
              </span>
            </el-option>
          </el-select>
          <el-icon v-if="sides[s].loading" class="is-loading"><ei-loading /></el-icon>
          <el-tooltip v-if="sides[s].error" :content="sides[s].error ?? ''" placement="bottom">
            <el-icon class="cc-err"><ei-warning-filled /></el-icon>
          </el-tooltip>
          <el-tooltip v-if="sides[s].type === 'live' && sides[s].settings && !isCompanyId(sides[s].connectionId)" :content="$t('configCompare:snapshot.save')" placement="bottom">
            <el-button :aria-label="$t('configCompare:snapshot.save')" size="small" text circle @click="saveSnapshot(s)"><el-icon><ei-camera /></el-icon></el-button>
          </el-tooltip>
        </div>
        <el-tooltip v-if="s === 'a'" :content="$t('configCompare:swap')" placement="bottom">
          <el-button :aria-label="$t('configCompare:swap')" size="small" circle @click="swap"><el-icon><ei-sort /></el-icon></el-button>
        </el-tooltip>
      </template>
      <div class="cc-actions">
        <el-button type="primary" size="small" :loading="busy" @click="run">{{ $t('configCompare:compare') }}</el-button>
        <el-dropdown v-if="diff" trigger="click" size="small" @command="script">
          <el-button size="small" :loading="scripting">{{ $t('configCompare:script.button') }}</el-button>
          <template #dropdown>
            <el-dropdown-menu>
              <el-dropdown-item command="b" :disabled="!canScript('b')">{{ $t('configCompare:script.match', { target: names.b, source: names.a }) }}</el-dropdown-item>
              <el-dropdown-item command="a" :disabled="!canScript('a')">{{ $t('configCompare:script.match', { target: names.a, source: names.b }) }}</el-dropdown-item>
            </el-dropdown-menu>
          </template>
        </el-dropdown>
        <el-dropdown v-if="diff" trigger="click" size="small" @command="exportAs">
          <el-button size="small"><el-icon><ei-download /></el-icon>&nbsp;{{ $t('configCompare:export.button') }}</el-button>
          <template #dropdown>
            <el-dropdown-menu>
              <el-dropdown-item command="html">{{ $t('configCompare:export.html') }}</el-dropdown-item>
              <el-dropdown-item command="csv">{{ $t('configCompare:export.csv') }}</el-dropdown-item>
            </el-dropdown-menu>
          </template>
        </el-dropdown>
      </div>
    </div>

    <div v-if="!diff" class="cc-empty">
      <p v-if="busy">{{ $t('configCompare:loading') }}</p>
      <p v-else>{{ $t('configCompare:intro') }}</p>
    </div>

    <div v-else class="cc-body">
      <div class="cc-head">
        <div class="cc-version" :class="{ diff: !diff.version.same }">
          <span class="cc-label">{{ $t('configCompare:version') }}</span>
          <span v-for="s in (['a', 'b'] as Side[])" :key="s" class="cc-ver"><span class="cc-who" :title="names[s]">{{ names[s] }}</span>: {{ versionText(s) }}</span>
          <span v-if="diff.version.same" class="cc-muted">{{ $t('configCompare:versionSame') }}</span>
        </div>
        <div v-for="s in (['a', 'b'] as Side[]).filter((x) => notesOf(x).length)" :key="s" class="cc-notes">
          <span class="cc-label">{{ $t('configCompare:notes') }} (<span class="cc-as-is">{{ names[s] }}</span>)</span>
          <span v-for="(n, i) in notesOf(s)" :key="i">{{ tb(n) }}</span>
        </div>
        <div class="cc-filters">
          <button
            v-for="st in STATUSES" :key="st" type="button" class="cc-chip" :class="[st, { off: !statuses[st] }]"
            :aria-pressed="statuses[st]" @click="statuses[st] = !statuses[st]"
           :title="statusText(st)"><span class="cc-chip-text">{{ statusText(st) }}</span> {{ diff.counts[st] }}</button>
          <el-input v-model="search" size="small" clearable class="cc-search" :placeholder="$t('configCompare:filter.search')" />
          <el-select v-model="scope" size="small" class="cc-scope">
            <el-option :label="$t('configCompare:scope.all')" value="all" />
            <el-option :label="$t('configCompare:scope.server')" value="server" />
            <el-option :label="$t('configCompare:scope.database')" value="database" />
          </el-select>
          <el-tooltip :content="$t('configCompare:filter.hostHint')" placement="bottom">
            <el-checkbox v-model="showHost" size="small">{{ $t('configCompare:filter.showHost') }}</el-checkbox>
          </el-tooltip>
        </div>
      </div>

      <el-tabs v-model="activeTab" class="cc-tabs">
        <el-tab-pane name="settings" :label="`${$t('configCompare:tabs.settings')} (${rows.length})`">
          <div class="cc-table" role="table">
            <div class="cc-row cc-th" role="row">
              <span class="cc-c-sel"><el-checkbox :model-value="allOn" size="small" @change="(v: string | number | boolean) => toggleAll(!!v)" /></span>
              <span class="cc-c-name">{{ $t('configCompare:col.name') }}</span>
              <span class="cc-c-scope">{{ $t('configCompare:col.scope') }}</span>
              <span class="cc-c-val" :title="names.a">{{ names.a }}</span>
              <span class="cc-c-val" :title="names.b">{{ names.b }}</span>
              <span class="cc-c-def">{{ $t('configCompare:col.default') }}</span>
              <span class="cc-c-src">{{ $t('configCompare:col.source') }}</span>
            </div>
            <div v-if="!rows.length" class="cc-none">{{ $t('configCompare:empty') }}</div>
            <template v-for="r in rows" :key="r.key">
              <div class="cc-row" :class="r.status" role="row" @click="expanded = expanded === r.key ? null : r.key">
                <span class="cc-c-sel" @click.stop>
                  <el-checkbox
                    v-if="r.status !== 'same'" :model-value="selected.has(r.key)" :disabled="!selectable(r)" size="small"
                    @change="(v: string | number | boolean) => toggle('settings', r.key, !!v)"
                  />
                </span>
                <span class="cc-c-name">
                  <span class="cc-name" :title="r.name">{{ r.name }}</span>
                  <span class="cc-badges">
                    <el-tooltip v-if="r.restart" :content="$t('configCompare:badge.restart')"><el-icon><ei-refresh /></el-icon></el-tooltip>
                    <el-tooltip v-if="r.a?.pending_restart || r.b?.pending_restart" :content="$t('configCompare:badge.pending')"><el-icon class="cc-warn"><ei-clock /></el-icon></el-tooltip>
                    <el-tooltip v-if="r.readOnly" :content="$t('configCompare:badge.readOnly')"><el-icon><ei-lock /></el-icon></el-tooltip>
                    <el-tooltip v-if="r.sealed" :content="$t('configCompare:badge.sealed')"><el-icon><ei-key /></el-icon></el-tooltip>
                    <el-tooltip v-if="r.hostSpecific" :content="$t('configCompare:badge.host')"><el-icon><ei-location /></el-icon></el-tooltip>
                  </span>
                  <span v-if="r.category" class="cc-cat">{{ r.category }}</span>
                </span>
                <span class="cc-c-scope">{{ r.scope === 'server' || r.scope === 'database' ? $t(`configCompare:scope.${r.scope}`) : r.scope }}</span>
                <span class="cc-c-val" :title="display(r.a)">{{ display(r.a) }}</span>
                <span class="cc-c-val" :title="display(r.b)">{{ display(r.b) }}</span>
                <span class="cc-c-def" :title="r.a?.default ?? r.b?.default ?? ''">{{ r.a?.default ?? r.b?.default ?? '' }}</span>
                <span class="cc-c-src">{{ [r.a?.source, r.b?.source].filter(Boolean).join(' / ') }}</span>
              </div>
              <div v-if="expanded === r.key" class="cc-desc">{{ r.a?.description || r.b?.description || $t('configCompare:noDescription') }}</div>
            </template>
          </div>
        </el-tab-pane>
        <el-tab-pane name="extensions" :label="`${$t('configCompare:tabs.extensions')} (${extRows.length})`">
          <div class="cc-table" role="table">
            <div class="cc-row cc-th" role="row">
              <span class="cc-c-sel" />
              <span class="cc-c-name">{{ $t('configCompare:col.extension') }}</span>
              <span class="cc-c-scope">{{ $t('configCompare:col.kind') }}</span>
              <span class="cc-c-val" :title="names.a">{{ names.a }}</span>
              <span class="cc-c-val" :title="names.b">{{ names.b }}</span>
              <span class="cc-c-def">{{ $t('configCompare:col.status') }}</span>
            </div>
            <div v-if="!extRows.length" class="cc-none">{{ $t('configCompare:empty') }}</div>
            <div v-for="r in extRows" :key="r.key" class="cc-row" :class="r.status" role="row">
              <span class="cc-c-sel">
                <el-checkbox
                  v-if="r.status !== 'same'" :model-value="selectedExt.has(r.key)" size="small"
                  @change="(v: string | number | boolean) => toggle('extensions', r.key, !!v)"
                />
              </span>
              <span class="cc-c-name"><span class="cc-name">{{ r.name }}</span></span>
              <span class="cc-c-scope">{{ r.kind }}</span>
              <span class="cc-c-val">{{ r.a ? (r.a.version ?? '✓') + (r.a.status ? ` · ${r.a.status}` : '') : '' }}</span>
              <span class="cc-c-val">{{ r.b ? (r.b.version ?? '✓') + (r.b.status ? ` · ${r.b.status}` : '') : '' }}</span>
              <span class="cc-c-def" :title="statusText(r.status, 'statusOne')">{{ statusText(r.status, 'statusOne') }}</span>
            </div>
          </div>
        </el-tab-pane>
      </el-tabs>
      <p class="cc-hint">{{ $t('configCompare:script.hint') }}</p>
    </div>
  </div>
</template>

<style scoped>
.cc { display: flex; flex-direction: column; height: 100%; min-height: 0; }
/* Narrow windows: each side and the buttons wrap to their own line. */
.cc-bar { display: flex; flex-wrap: wrap; align-items: center; gap: 8px 10px; padding: 8px 12px; border-bottom: 1px solid var(--nm-border); min-width: 0; }
.cc-side { flex: 1 1 380px; min-width: 0; display: flex; align-items: center; gap: 6px; }
.cc-side .cc-type { flex: 0 0 110px; }
.cc-side .cc-conn { flex: 1.3 1 150px; min-width: 80px; }
.cc-side .cc-db { flex: 1 1 120px; min-width: 70px; }
.cc-side > :not(.el-select) { flex: none; }
.cc-actions { flex: none; display: flex; align-items: center; gap: 6px; margin-left: auto; }
.cc-err { color: var(--nm-danger); }
.cc-warn { color: var(--nm-warning); }
.cc-snap { display: flex; align-items: center; justify-content: space-between; gap: 8px; }
.cc-snap-name { overflow: hidden; text-overflow: ellipsis; }
.cc-empty { flex: 1; display: flex; align-items: center; justify-content: center; color: var(--nm-text-muted); text-align: center; padding: 24px; }
.cc-empty p { margin: 0; max-width: 560px; }
.cc-body { flex: 1; min-height: 0; display: flex; flex-direction: column; padding: 8px 12px 0; }
.cc-head { display: flex; flex-direction: column; gap: 6px; }
.cc-version, .cc-notes { display: flex; flex-wrap: wrap; gap: 4px 14px; font-size: 12.5px; }
.cc-version.diff span:not(.cc-label) { color: var(--nm-warning); }
/* The sides' names: long ones end in an ellipsis, the tooltip has them whole. */
.cc-who, .cc-chip-text { display: inline-block; vertical-align: bottom; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.cc-who { max-width: 24em; font-weight: 600; }
.cc-chip-text { max-width: 18em; }
.cc-as-is { text-transform: none; letter-spacing: 0; }
.cc-notes { color: var(--nm-text-muted); }
.cc-label { font-size: 11px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.04em; color: var(--nm-text-muted); }
.cc-muted { color: var(--nm-text-muted); }
.cc-filters { display: flex; flex-wrap: wrap; align-items: center; gap: 6px 10px; }
.cc-chip { font: inherit; font-size: 11.5px; padding: 1px 8px; border: 1px solid transparent; border-radius: 10px; background: var(--ide-hover); cursor: pointer; }
.cc-chip.off { background: transparent; border-color: var(--nm-border); opacity: 0.55; }
.cc-search { width: 200px; }
.cc-scope { width: 150px; }
.cc-tabs { flex: 1; min-height: 0; display: flex; flex-direction: column; }
.cc-tabs :deep(.el-tabs__content) { flex: 1; min-height: 0; overflow: auto; }
.cc-table { font-size: 12.5px; }
.cc-row { display: flex; align-items: center; gap: 8px; min-height: 26px; padding: 2px 4px; border-bottom: 1px solid var(--nm-border); cursor: default; }
.cc-row:not(.cc-th):hover { background: var(--ide-hover); }
.cc-th { position: sticky; top: 0; z-index: 1; background: var(--ide-editor, var(--nm-bg)); font-size: 11px; font-weight: 600; color: var(--nm-text-muted); text-transform: uppercase; letter-spacing: 0.03em; }
.cc-th .cc-c-val { font-family: inherit; text-transform: none; letter-spacing: 0; }
.cc-row.changed .cc-c-val { color: var(--nm-warning); }
.cc-row.onlyA .cc-c-val, .cc-row.onlyB .cc-c-val { color: var(--nm-accent); }
.cc-c-sel { flex: 0 0 22px; display: flex; justify-content: center; }
.cc-c-name { flex: 2 1 220px; min-width: 0; display: flex; flex-wrap: wrap; align-items: center; gap: 2px 6px; }
.cc-name { font-family: var(--nm-mono, monospace); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.cc-badges { display: inline-flex; gap: 3px; color: var(--nm-text-muted); }
.cc-cat { flex-basis: 100%; font-size: 11px; color: var(--nm-text-muted); }
.cc-c-scope { flex: 0 0 80px; color: var(--nm-text-muted); }
.cc-c-val { flex: 1.5 1 160px; min-width: 0; font-family: var(--nm-mono, monospace); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.cc-c-def { flex: 1 1 110px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--nm-text-muted); }
.cc-c-src { flex: 1 1 120px; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--nm-text-muted); }
.cc-desc { padding: 4px 8px 8px 34px; font-size: 12px; color: var(--nm-text-muted); border-bottom: 1px solid var(--nm-border); }
.cc-none { padding: 16px; color: var(--nm-text-muted); }
.cc-hint { margin: 6px 0; font-size: 11.5px; color: var(--nm-text-muted); }
</style>
