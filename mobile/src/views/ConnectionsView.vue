<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { useTranslation } from 'i18next-vue';
import { api, errorText, type ConnectionItem } from '../api';
import { connectionColor, folderLevel, folderPath, searchConnections, validPath } from '../folderTree';

// The computer's connections, in its explorer's folders: a level shows its
// subfolders, then its own connections (folderTree.ts). `path` (folder ids
// from the top) lives in App, which ties it to the phone's back button.

const props = defineProps<{ desktop: string; fingerprint: string; path: string[] }>();
const emit = defineEmits<{
  open: [conn: ConnectionItem, canKill: boolean];
  unpair: [];
  /** Into a subfolder of the level shown. */
  enter: [folderId: string];
  /** Up `levels` folders (the back arrow: 1; a folder in the header: more). */
  up: [levels: number];
}>();
const { t } = useTranslation();
const list = ref<ConnectionItem[] | null>(null);
const canKill = ref(false);
const error = ref('');
const loading = ref(false);
const filter = ref('');
const via = ref<'local' | 'internet' | null>(null);

/** The folder shown: `path`, or what is left of it after a refresh. */
const at = computed(() => validPath(list.value ?? [], props.path));
const level = computed(() => folderLevel(list.value ?? [], at.value));
const crumbs = computed(() => folderPath(list.value ?? [], at.value));
const found = computed(() => (filter.value.trim() ? searchConnections(list.value ?? [], filter.value) : null));
const where = (c: ConnectionItem) => (c.folders ?? []).map((f) => f.name).join(' › ');

async function load() {
  loading.value = true;
  error.value = '';
  try {
    const hello = await api.hello();
    canKill.value = hello.can_kill;
    list.value = await api.connections();
    via.value = (await api.status()).via;
  } catch (e) {
    error.value = errorText(e);
  } finally {
    loading.value = false;
  }
}

function confirmUnpair() {
  if (confirm(t('connections.unpairConfirm'))) emit('unpair');
}

onMounted(load);
</script>

<template>
  <div>
    <div class="bar">
      <button v-if="at.length" :aria-label="$t('connections.back')" @click="emit('up', props.path.length - at.length + 1)">‹</button>
      <h1>{{ crumbs.length ? crumbs[crumbs.length - 1].name : desktop }}</h1>
      <span v-if="via" class="via" :class="via">{{ $t(`connections.via.${via}`) }}</span>
      <button :disabled="loading" @click="load">↻</button>
    </div>
    <div class="page">
      <p v-if="error" class="error">{{ error }}</p>
      <nav v-if="crumbs.length > 1 && !found" class="crumbs muted">
        <template v-for="(f, i) in crumbs" :key="f.id">
          <span v-if="i" aria-hidden="true">›</span>
          <button v-if="i < crumbs.length - 1" @click="emit('up', props.path.length - i - 1)">{{ f.name }}</button>
          <span v-else class="here">{{ f.name }}</span>
        </template>
      </nav>
      <input v-if="list && list.length > 6" v-model="filter" :placeholder="$t('connections.filter')" autocapitalize="off" autocorrect="off" spellcheck="false" />
      <p v-if="list && !list.length" class="muted">{{ $t('connections.none') }}</p>
      <template v-if="found">
        <p v-if="!found.length" class="muted">{{ $t('connections.noMatch') }}</p>
        <button v-for="c in found" :key="c.id" class="conn" @click="emit('open', c, canKill)">
          <span class="dot" :style="{ background: connectionColor(c) || 'var(--text-dim)' }" />
          <span class="text">
            <span class="name">{{ c.name }}</span>
            <span v-if="c.folders?.length" class="muted path">{{ where(c) }}</span>
          </span>
          <span class="muted">{{ c.engine }}</span>
        </button>
      </template>
      <template v-else>
        <button v-for="f in level.folders" :key="f.id" class="conn folder" @click="emit('enter', f.id)">
          <span class="dot" :style="{ background: f.color || 'var(--text-dim)' }" />
          <span class="text"><span class="name">{{ f.name }}</span></span>
          <span class="muted">{{ f.count }}</span>
          <span class="muted" aria-hidden="true">›</span>
        </button>
        <button v-for="c in level.connections" :key="c.id" class="conn" @click="emit('open', c, canKill)">
          <span class="dot" :style="{ background: connectionColor(c) || 'var(--text-dim)' }" />
          <span class="text"><span class="name">{{ c.name }}</span></span>
          <span class="muted">{{ c.engine }}</span>
        </button>
      </template>
      <p v-if="loading && !list" class="muted">{{ $t('connections.loading') }}</p>
      <div v-if="!at.length" class="foot muted">
        <p>{{ $t('connections.thisPhone', { code: fingerprint }) }}</p>
        <button @click="confirmUnpair">{{ $t('connections.unpair') }}</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.conn { display: flex; align-items: center; gap: 10px; text-align: left; padding: 14px; border: 1px solid var(--border); }
.conn .text { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
.conn .name { color: var(--text-strong); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.conn .path { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.conn.folder .dot { border-radius: 3px; }
.dot { width: 10px; height: 10px; border-radius: 50%; flex: none; }
.crumbs { display: flex; flex-wrap: wrap; align-items: center; gap: 4px; }
.crumbs button { padding: 4px 6px; background: transparent; color: var(--accent); font-size: 13px; }
.crumbs .here { color: var(--text-strong); }
.via { font-size: 12px; padding: 3px 8px; border-radius: 10px; background: var(--bg-elev); color: var(--text-dim); white-space: nowrap; }
.via.internet { color: var(--accent); }
.foot { margin-top: 24px; display: flex; flex-direction: column; gap: 8px; }
</style>
