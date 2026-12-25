<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { errorMessage } from '../api/client';
import { mcpApi, mcpSnippets, MCP_SETUP_TARGETS, type McpClientSetup, type McpSetupPreview, type McpSetupTarget, type McpStatus } from '../api/mcp';
import { canRemove, setupAction } from '../composables/mcpSetup';
import { confirmBox } from '../composables/confirm';
import { tb } from '../i18n/backend';

// How to connect each assistant to DBine's MCP server: one tab per client,
// with what to run or where to paste it, and a copy button. For the clients
// DBine can configure itself (mcp/install.rs), an Install / Update / Remove
// bar that shows what it writes, and where, before writing.

/** `token`: the real one right after creating a client, else `<token>`. */
const props = defineProps<{ url: string; token: string }>();
const emit = defineEmits<{ copy: [text: string]; changed: [status: McpStatus | null] }>();
const { t } = useTranslation();

type Client = 'claude' | 'claudeDesktop' | 'cursor' | 'codex' | 'vscode' | 'windsurf' | 'chatgpt';
const CLIENTS: { id: Client; label: string }[] = [
  { id: 'claude', label: 'Claude Code' },
  { id: 'claudeDesktop', label: 'Claude Desktop' },
  { id: 'cursor', label: 'Cursor' },
  { id: 'codex', label: 'Codex' },
  { id: 'vscode', label: 'VS Code' },
  { id: 'windsurf', label: 'Windsurf' },
  { id: 'chatgpt', label: 'ChatGPT' },
];
const active = ref<Client>('claude');
const snippets = computed(() => mcpSnippets(props.url, props.token));
const text = computed(() => (active.value === 'chatgpt' ? '' : snippets.value[active.value]));

// -- install ---------------------------------------------------------------------------
/** A real token to write, when this is the new client's dialog. */
const given = computed(() => (props.token.startsWith('dbine_') ? props.token : undefined));
const setups = ref<McpClientSetup[]>([]);
const busy = ref(false);
const preview = ref<McpSetupPreview | null>(null);

function setupOf(id: Client) {
  return setups.value.find((s) => s.target === id);
}
function installable(id: Client): id is McpSetupTarget {
  return (MCP_SETUP_TARGETS as string[]).includes(id);
}
function stateText(s: McpClientSetup) {
  return t(`mcp:install.state.${s.state}`, { app: s.label, client: s.client ?? '', error: tb(s.error ?? '') });
}

async function loadSetups() {
  try {
    setups.value = await mcpApi.clientSetups();
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

async function ask(target: McpSetupTarget) {
  busy.value = true;
  try {
    preview.value = await mcpApi.setupPreview(target, given.value);
  } catch (e) {
    ElMessage.error(errorMessage(e));
    await loadSetups();
  } finally {
    busy.value = false;
  }
}

async function install() {
  const p = preview.value;
  if (!p) return;
  busy.value = true;
  try {
    const done = await mcpApi.install(p.target, given.value);
    setups.value = done.setups;
    preview.value = null;
    ElMessage.success({ message: t('mcp:install.done', { app: setupOf(p.target)?.label ?? '' }), duration: 4000 });
    emit('changed', done.status);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    busy.value = false;
  }
}

async function remove(s: McpClientSetup) {
  try {
    await confirmBox(t('mcp:install.removeConfirm', { app: s.label, path: s.path }), t('mcp:install.removeTitle', { app: s.label }), {
      confirmButtonText: t('mcp:install.remove'), cancelButtonText: t('common:cancel'), type: 'warning',
    });
  } catch { return; }
  busy.value = true;
  try {
    setups.value = await mcpApi.uninstall(s.target);
    ElMessage.success({ message: t('mcp:install.removed', { app: s.label }), duration: 3000 });
    emit('changed', null);
  } catch (e) {
    ElMessage.error(errorMessage(e));
  } finally {
    busy.value = false;
  }
}

const previewLabel = computed(() => (preview.value ? setupOf(preview.value.target)?.label ?? '' : ''));

onMounted(loadSetups);
</script>

<template>
  <el-tabs v-model="active" class="mcs">
    <el-tab-pane v-for="c in CLIENTS" :key="c.id" :name="c.id" :label="c.label">
      <div v-if="installable(c.id) && setupOf(c.id)" class="mcs-install" :class="`is-${setupOf(c.id)!.state}`">
        <span class="mcs-state">{{ stateText(setupOf(c.id)!) }}</span>
        <el-button
          v-if="setupAction(setupOf(c.id))"
          size="small"
          :type="setupAction(setupOf(c.id)) === 'update' ? 'warning' : 'primary'"
          :loading="busy"
          @click="ask(c.id as McpSetupTarget)"
        >{{ $t(`mcp:install.${setupAction(setupOf(c.id))}`) }}</el-button>
        <el-button v-if="canRemove(setupOf(c.id))" size="small" text type="danger" :disabled="busy" @click="remove(setupOf(c.id)!)">
          {{ $t('mcp:install.remove') }}
        </el-button>
      </div>
      <p class="mcs-where">{{ $t(`mcp:setup.${c.id}`) }}</p>
      <div v-if="c.id !== 'chatgpt'" class="mcs-snip">
        <pre class="nm-selectable">{{ text }}</pre>
        <el-button size="small" @click="emit('copy', text)"><el-icon><ei-document-copy /></el-icon>&nbsp;{{ $t('mcp:copy') }}</el-button>
      </div>
    </el-tab-pane>
  </el-tabs>

  <!-- What installing writes, and where: nothing is written before this yes. -->
  <el-dialog :model-value="!!preview" :title="$t('mcp:install.confirmTitle', { app: previewLabel })" width="600px" append-to-body @close="preview = null">
    <template v-if="preview">
      <p class="mcs-p">{{ $t(`mcp:install.action.${preview.command ? 'command' : preview.action}`, { path: preview.path }) }}</p>
      <pre v-if="preview.command" class="mcs-pre nm-selectable">{{ preview.command }}</pre>
      <pre v-else class="mcs-pre nm-selectable">{{ preview.content }}</pre>
      <p v-if="preview.new_client" class="mcs-p">{{ $t('mcp:install.newClient', { name: preview.new_client }) }}</p>
      <p v-else-if="preview.client" class="mcs-p">{{ $t('mcp:install.reuse', { name: preview.client }) }}</p>
      <p class="mcs-p mcs-dim">{{ $t('mcp:install.tokenHidden') }} {{ $t('mcp:install.restart', { app: previewLabel }) }}</p>
    </template>
    <template #footer>
      <el-button @click="preview = null">{{ $t('common:cancel') }}</el-button>
      <el-button type="primary" :loading="busy" @click="install">{{ $t(preview?.action === 'update' ? 'mcp:install.update' : 'mcp:install.install') }}</el-button>
    </template>
  </el-dialog>
</template>

<style scoped>
.mcs :deep(.el-tabs__header) { margin-bottom: 8px; }
.mcs-where { margin: 0 0 6px; font-size: 12px; color: var(--nm-text-dim); line-height: 1.5; }
.mcs-snip { display: flex; align-items: flex-start; gap: 8px; }
.mcs-snip pre, .mcs-pre {
  flex: 1; margin: 0; padding: 8px 10px; overflow: auto; max-height: 220px;
  border: 1px solid var(--nm-border); border-radius: 4px; background: var(--ide-editor, var(--nm-bg-elev));
  font-family: var(--nm-mono); font-size: 11.5px; color: var(--nm-text-strong); white-space: pre-wrap; word-break: break-all;
}
.mcs-install {
  display: flex; align-items: center; gap: 8px; margin: 0 0 8px; padding: 6px 10px; border-radius: 6px; font-size: 12px;
  border: 1px solid var(--nm-border); background: var(--nm-bg-elev);
}
.mcs-install .mcs-state { flex: 1; min-width: 0; color: var(--nm-text-dim); line-height: 1.5; }
.mcs-install.is-installed .mcs-state { color: var(--nm-success); }
.mcs-install.is-outdated .mcs-state { color: var(--nm-warning); }
.mcs-install.is-malformed .mcs-state { color: var(--nm-danger); }
.mcs-p { margin: 0 0 8px; font-size: 12.5px; line-height: 1.5; word-break: break-word; }
.mcs-pre { margin: 0 0 10px; }
.mcs-dim { color: var(--nm-text-dim); font-size: 12px; }
</style>
