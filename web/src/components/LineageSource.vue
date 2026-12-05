<script setup lang="ts">
// The detail panel's part for a card of another system (a lineage's grey card): a source outside
// the database (which saved connection is it? "Ver su linaje en…", a picker remembered for next
// time, or "Crear conexión desde la fuente…") or a Power BI report / dashboard that reads the
// object (its link). The diagram (or the database view) does what "follow" asks.
import { computed, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { api, errorMessage } from '../api/client';
import type { ExternalRef, SourceCandidate, SourceMatch } from '../api/types';
import { openExternalLink } from '../composables/externalLink';
import { autoStep, destination, loginReady, planForSource } from '../composables/lineageSource';
import { useConnectionsStore } from '../stores/connections';
import EngineIcon from './EngineIcon.vue';
import LinkText from './LinkText.vue';

const props = defineProps<{
  /** The connection whose lineage shows the card. */
  connectionId: string;
  source: ExternalRef;
  /** The parent is following a link right now. */
  busy?: boolean;
}>();
const emit = defineEmits<{ follow: [candidate: SourceCandidate] }>();
const { t } = useTranslation();
const conns = useConnectionsStore();

/** A report or dashboard that reads the object: it has a link, not a connection. */
const consumer = computed(() => /^Power BI (report|dashboard)$/i.test(props.source.system ?? ''));
const link = computed(() => (/^https?:\/\//i.test(props.source.detail ?? '') ? props.source.detail! : null));

const match = ref<SourceMatch | null>(null);
const loading = ref(false);
const error = ref('');
const chosen = ref('');
let seq = 0;

async function resolve() {
  if (consumer.value) return;
  const mine = ++seq;
  loading.value = true;
  error.value = '';
  try {
    const m = await api.lineageResolveSource(props.connectionId, props.source);
    if (mine !== seq) return;
    match.value = m;
    chosen.value = m.candidates[0]?.connection_id ?? '';
  } catch (e) {
    if (mine !== seq) return;
    match.value = null;
    error.value = errorMessage(e);
  } finally {
    if (mine === seq) loading.value = false;
  }
}
watch(() => [props.connectionId, props.source], () => { match.value = null; void resolve(); }, { immediate: true });
// A connection created from the source: look again, it may be the one now.
watch(() => conns.list.length, () => void resolve());

const one = computed(() => (match.value?.status === 'one' ? match.value.candidates[0] : null));
const via = (c: SourceCandidate) => t(`dependencies:cross.via.${c.via}`);

async function pick() {
  const m = match.value;
  const c = m?.candidates.find((x) => x.connection_id === chosen.value);
  if (!m || !c) return;
  try {
    // Several matched: the choice is remembered, so it isn't asked again.
    await api.lineageLinkSource(m.signature, c.via === 'enterprise' ? null : c.connection_id);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
  emit('follow', c);
}
async function unlink() {
  if (!match.value) return;
  try {
    await api.lineageLinkSource(match.value.signature, null);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
  await resolve();
}
/** With one connection the source is followed as the card is selected. With none, nothing connects on
 *  its own: the panel shows where a new connection would point, with the engine's login form or just
 *  the button. That connection is the lineage's own, hidden from the explorer. */
const plan = computed(() => planForSource(match.value));
const user = ref('');
const password = ref('');
const remember = ref(true);
const connecting = ref(false);
const failed = ref('');
// Followed on its own once per source: a failure leaves the button for another try.
let auto = '';
watch(plan, (p) => {
  const m = match.value;
  if (!p || !m || props.busy || connecting.value || auto === m.signature + p.kind) return;
  if (autoStep(p) && p.kind === 'follow') {
    auto = m.signature + p.kind;
    void go(p.candidate);
  }
});
watch(() => [props.connectionId, props.source], () => {
  auto = '';
  failed.value = '';
  user.value = '';
  password.value = '';
});
watch(match, (m) => { if (m?.prefill?.username && !user.value) user.value = m.prefill.username; });

/** Follow a candidate. The lineage's own connection is connected here (it asks for a password when it
 *  needs one and says why when it can't). */
async function go(c: SourceCandidate) {
  failed.value = '';
  if (c.via === 'internal') {
    connecting.value = true;
    try {
      await conns.loadHidden();
      if (!(await conns.ensureConnected(c.connection_id))) {
        failed.value = t('dependencies:cross.cantConnect', { name: c.name });
        return;
      }
    } catch (e) {
      failed.value = errorMessage(e);
      return;
    } finally {
      connecting.value = false;
    }
  }
  emit('follow', c);
}

/** Connect to the source through the lineage's internal connection (read-only, not in the explorer);
 *  `remember` keeps the password in the keychain, otherwise it is this run's. A login that fails is
 *  forgotten, so the form is here again (and a wrong password is not kept). */
async function connect() {
  const p = plan.value;
  if (p?.kind === 'login' && !loginReady(user.value)) return;
  connecting.value = true;
  failed.value = '';
  let made = '';
  try {
    const login = p?.kind === 'login' ? { username: user.value.trim(), password: password.value, remember: remember.value } : {};
    const r = await api.lineageOpenSource(props.connectionId, props.source, login);
    if (r.needs_user) return;
    made = r.connection_id;
    await conns.loadHidden();
    if (!(await conns.ensureConnected(r.connection_id))) {
      failed.value = t('dependencies:cross.cantConnect', { name: r.name });
      await conns.forgetHidden(r.connection_id).catch(() => undefined);
      made = '';
      return;
    }
    password.value = '';
    emit('follow', { connection_id: r.connection_id, name: r.name, driver: r.driver, via: 'internal' });
  } catch (e) {
    failed.value = errorMessage(e);
    if (made) await conns.forgetHidden(made).catch(() => undefined);
  } finally {
    connecting.value = false;
  }
}
</script>

<template>
  <div class="ls">
    <template v-if="consumer">
      <div class="ls-dim">{{ $t('dependencies:cross.reader') }}</div>
      <el-button v-if="link" size="small" @click="openExternalLink(link)">{{ $t('dependencies:cross.openLink') }}</el-button>
      <div v-if="source.detail && !link" class="ls-dim"><LinkText :text="source.detail" /></div>
    </template>
    <template v-else>
      <div v-if="loading" class="ls-dim"><el-icon class="is-loading"><ei-loading /></el-icon> {{ $t('dependencies:cross.resolving') }}</div>
      <div v-else-if="error" class="ls-dim">{{ $t('dependencies:lineage.error', { error }) }}</div>
      <template v-else-if="match">
        <template v-if="one">
          <div class="ls-conn"><EngineIcon :id="one.driver" :name="one.driver" :size="14" /> <strong>{{ one.name }}</strong> <span class="ls-dim">· {{ via(one) }}</span></div>
          <div class="ls-actions">
            <el-button size="small" type="primary" :loading="busy || connecting" @click="go(one)">{{ $t('dependencies:cross.follow', { name: one.name }) }}</el-button>
            <el-button v-if="one.via === 'link'" size="small" @click="unlink">{{ $t('dependencies:cross.unlink') }}</el-button>
          </div>
        </template>
        <template v-else-if="match.status === 'many'">
          <div class="ls-dim">{{ $t('dependencies:cross.many') }}</div>
          <el-select v-model="chosen" size="small" class="ls-pick" :aria-label="$t('dependencies:cross.pick')">
            <el-option v-for="c in match.candidates" :key="c.connection_id" :value="c.connection_id" :label="`${c.name} · ${via(c)}`">
              <span class="ls-opt"><EngineIcon :id="c.driver" :name="c.driver" :size="14" /> {{ c.name }}</span>
            </el-option>
          </el-select>
          <div class="ls-actions">
            <el-button size="small" type="primary" :loading="busy" :disabled="!chosen" @click="pick">{{ $t('dependencies:cross.followPicked') }}</el-button>
          </div>
          <div class="ls-dim">{{ $t('dependencies:cross.remembered') }}</div>
        </template>
        <template v-else-if="plan?.kind === 'login'">
          <div class="ls-dim">{{ $t('dependencies:cross.loginIntro', { source: destination(match.prefill) }) }}</div>
          <form class="ls-form" autocomplete="off" @submit.prevent="connect">
            <el-input v-model="user" size="small" :placeholder="$t('dependencies:cross.user')" :aria-label="$t('dependencies:cross.user')" autocomplete="off" data-ls-user />
            <el-input v-model="password" size="small" type="password" show-password :placeholder="$t('dependencies:cross.password')" :aria-label="$t('dependencies:cross.password')" autocomplete="new-password" data-ls-password />
            <el-checkbox v-model="remember" size="small" data-ls-remember>{{ $t('dependencies:cross.remember') }}</el-checkbox>
            <div class="ls-actions">
              <el-button size="small" type="primary" native-type="submit" :loading="connecting || busy" :disabled="!loginReady(user)">{{ $t('common:connect') }}</el-button>
            </div>
          </form>
          <div class="ls-dim">{{ $t('dependencies:cross.loginNote') }}</div>
        </template>
        <template v-else-if="plan?.kind === 'connect'">
          <div class="ls-conn" data-ls-destination>
            <EngineIcon :id="match.prefill!.driver" :name="match.prefill!.driver" :size="14" /> <strong class="ls-dest">{{ destination(match.prefill) }}</strong>
          </div>
          <div class="ls-actions">
            <el-button size="small" type="primary" :loading="connecting || busy" data-ls-connect @click="connect">{{ $t('dependencies:cross.create') }}</el-button>
          </div>
          <div v-if="connecting" class="ls-dim"><el-icon class="is-loading"><ei-loading /></el-icon> {{ $t('dependencies:cross.connecting') }}</div>
        </template>
        <template v-else>
          <div class="ls-dim">{{ $t('dependencies:cross.noServer') }}</div>
          <!-- What ran it (a Databricks job, notebook…): its page in the workspace. -->
          <div v-if="link" class="ls-link"><LinkText :text="link" /></div>
        </template>
        <div v-if="failed" class="ls-err">{{ failed }}</div>
      </template>
    </template>
  </div>
</template>

<style scoped>
.ls { display: flex; flex-direction: column; gap: 6px; margin: 8px 0; font-size: 12px; }
.ls-link { font-family: var(--nm-mono); font-size: 11.5px; }
.ls-dim { color: var(--nm-text-dim); }
.ls-conn { display: flex; align-items: center; gap: 6px; color: var(--nm-text-strong); }
.ls-dest { overflow-wrap: anywhere; }
.ls-actions { display: flex; gap: 6px; flex-wrap: wrap; }
.ls-actions :deep(.el-button) { margin: 0; }
.ls-pick { width: 100%; }
.ls-form { display: flex; flex-direction: column; gap: 6px; }
.ls-err { color: var(--nm-danger, #f56c6c); }
.ls-opt { display: inline-flex; align-items: center; gap: 6px; }
</style>
