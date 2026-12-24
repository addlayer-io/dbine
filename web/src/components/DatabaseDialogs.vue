<script setup lang="ts">
import { ensureConnectedOrTell } from '../composables/connectionGate';
import { computed, ref, watch } from 'vue';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'i18next-vue';
import { tb } from '../i18n/backend';
import type { TableSchema } from '../api/schema-types';
import { dbKey, useConnectionsStore } from '../stores/connections';
import { useUiStore } from '../stores/ui';
import { newQuery } from '../composables/actions';
import ScriptGeneratorDialog from './ScriptGeneratorDialog.vue';
import ImportDialog from './ImportDialog.vue';
import RunScriptFileDialog from './RunScriptFileDialog.vue';

// Database-level dialogs opened from the explorer (generate script, export,
// import data, run a script file), fed with that database's objects.

const ui = useUiStore();
const conns = useConnectionsStore();
const { t } = useTranslation();

const d = computed(() => ui.dbDialog);
const driver = computed(() => (d.value ? conns.driverOf(d.value.connectionId) : undefined));
const objects = computed(() => (d.value ? conns.objects[dbKey(d.value.connectionId, d.value.database)]?.items ?? [] : []));
const kindLabels = computed(() => Object.fromEntries((driver.value?.object_kinds ?? []).map((k) => [k.id, tb(k.label)])));
const tables = ref<{
  schema: string | null; name: string; kind: string; columns: string[];
  primary_key: TableSchema['primary_key']; indexes: TableSchema['indexes'];
}[]>([]);
const ready = ref(false);

watch(d, async (v) => {
  ready.value = false;
  tables.value = [];
  if (!v) return;
  if (!(await ensureConnectedOrTell(v.connectionId))) { ui.closeDbDialog(); return; }
  await conns.loadAllObjects(v.connectionId, v.database);
  if (v.kind === 'import') {
    try {
      const s = await invoke<TableSchema[]>('database_schema', { args: { connection_id: v.connectionId, database: v.database } });
      // The keys go too: the import can match rows by one of them.
      tables.value = s.map((t) => ({
        schema: t.schema, name: t.name, kind: t.kind, columns: t.columns.map((c) => c.name), primary_key: t.primary_key, indexes: t.indexes,
      }));
    } catch { /* the dialog can still create a table */ }
  }
  ready.value = true;
});

const defaultSchema = computed(() => {
  if (!driver.value?.has_schemas) return null;
  return driver.value.dialect === 'mssql' ? 'dbo' : driver.value.dialect === 'postgres' ? 'public' : null;
});

function openScript(text: string, connectionId: string | null = null) {
  if (!d.value) return;
  // Converted to another engine: it opens on a connection of that engine.
  const db = d.value.database || t('dialogs:database.theDatabase');
  if (connectionId) newQuery(connectionId, '', text, t('dialogs:database.scriptNameConverted', { db }));
  else newQuery(d.value.connectionId, d.value.database, text, t('dialogs:database.scriptName', { db }));
}
function imported() {
  if (d.value) void conns.refreshDatabase(d.value.connectionId, d.value.database);
}
</script>

<template>
  <template v-if="d && ready && driver">
    <ScriptGeneratorDialog
      v-if="d.kind === 'script'"
      :connection-id="d.connectionId"
      :database="d.database"
      :objects="objects.map((o) => ({ kind: o.kind, schema: o.schema, name: o.name }))"
      :kind-labels="kindLabels"
      :language="driver.language"
      :dialect="driver.dialect"
      :supports-data="true"
      :driver-id="driver.id"
      :title="$t('dialogs:database.scriptTitle', { db: d.database })"
      @open-script="openScript"
      @close="ui.closeDbDialog()"
    />
    <ImportDialog
      v-else-if="d.kind === 'import'"
      :connection-id="d.connectionId"
      :database="d.database"
      :tables="tables"
      :designer-available="!!driver.designer"
      :default-schema="defaultSchema"
      :dialect="driver.dialect"
      :data-types="driver.designer?.data_types ?? []"
      @imported="imported"
      @close="ui.closeDbDialog()"
    />
    <RunScriptFileDialog
      v-else-if="d.kind === 'run'"
      :connection-id="d.connectionId"
      :database="d.database"
      @close="ui.closeDbDialog()"
    />
  </template>
</template>
