<script setup lang="ts">
import { ensureConnectedOrTell } from '../composables/connectionGate';
import ImportConnectionsDialog from './ImportConnectionsDialog.vue';
import ImportSuggestion from './ImportSuggestion.vue';
import SampleDatabases from './SampleDatabases.vue';
import SupportReminder from './SupportReminder.vue';
import TelemetryConsent from './TelemetryConsent.vue';
import UpdateNotice from './UpdateNotice.vue';
import SchemaIcon from './SchemaIcon.vue';
import { computed, nextTick, onBeforeUnmount, onMounted, reactive, ref, watch } from 'vue';
import { ElMessage } from 'element-plus';
import { useTranslation } from 'i18next-vue';
import { listOf, locale } from '../i18n';
import { tb } from '../i18n/backend';
import { errorMessage } from '../api/client';
import type { ConnectionFolder, DbObject, DriverInfo, KeyEntry, KeySearch, Permissions, ProjectInfo, SavedConnection, SavedQuery, SchemaInfo } from '../api/types';
import { useProjectsStore } from '../stores/projects';
import { dbKey, folderKey, objKey, useConnectionsStore, type FolderLoad, type FolderSpec, type KeyBrowse } from '../stores/connections';
import { confirmDisconnect, useTabsStore } from '../stores/tabs';
import { useServerJobsStore } from '../stores/serverJobs';
import { managementNode, type JobState } from '../composables/explorerManagement';
import { canCreate, schedulerItemMenu, schedulerKindMenu } from '../composables/schedulerActions';
import { serverJobMenu } from '../composables/serverJobActions';
import type { ServerJob } from '../api/jobs';
import type { SchedulerItem, SchedulerKind } from '../api/scheduler';
import SchedulerDialogs from './SchedulerDialogs.vue';
import { useUiStore } from '../stores/ui';
import { useSettingsStore } from '../stores/settings';
import { readJson, writeJson } from '../stores/storage';
import { confirmNative } from '../native';
import { samplesApi } from '../api/samples';
import { openSampleTour } from '../composables/sampleTour';
import { SAMPLE_CONNECTION_IDS, SAMPLES_FOLDER_ID } from '../composables/sampleDatabases';
import { createDatabase, creatingDatabase, deleteQuery, dropDatabase, dropObjects, duplicateQuery, newFromTemplate, newQuery, renameQuery } from '../composables/actions';
import {
  deleteSavedMigration, duplicateSavedMigration, newMigration, openSavedMigration, renameSavedMigration, savedMigrationState, type SavedMigrationState,
} from '../composables/savedMigrations';
import type { SavedMigration } from '../api/savedMigrations';
import { deleteSavedDiagram, duplicateSavedDiagram, newDiagram, openSavedDiagram, renameSavedDiagram } from '../composables/savedDiagrams';
import type { SavedDiagram } from '../api/savedDiagrams';
import type { SavedContext } from '../api/contexts';
import { deleteContext, newContext, renameContext, toggleContext } from '../composables/contexts';
import ContextMenu, { type MenuItem } from './ContextMenu.vue';
import EngineIcon from './EngineIcon.vue';
import KeySearchRow from './KeySearchRow.vue';
import CloneTableDialog from './CloneTableDialog.vue';
import VectorSearchDialog from './VectorSearchDialog.vue';
import VectorMapDialog from './VectorMapDialog.vue';
import SchemaDialog from './SchemaDialog.vue';
import CreateDatabaseDialog from './CreateDatabaseDialog.vue';
import DatabasePropertiesDialog from './DatabasePropertiesDialog.vue';
import GenerateDataDialog from './GenerateDataDialog.vue';
import DbDocsDialog from './DbDocsDialog.vue';
import ConnStringDialog from './ConnStringDialog.vue';
import { openConnString } from '../composables/connString';
import { openDbDocs } from '../composables/dbDocs';
import { KIND_ICONS } from '../composables/kindIcons';
import { tagColor } from '../composables/tags';
import { dropZone, planDrop, type DragItem, type DropOn, type DropZone } from '../composables/explorerDrop';
import { networkWay } from '../composables/networkForward';
import { badgeClass, foreignKeyColumns, indexTag, indexUsageEntry, loadIndexUsage, usageBadge, type UsageBadge } from '../composables/indexUsage';
import { indexVector, vectorLine, vectorTag } from '../composables/indexVectors';
import { otherKindFolders, revealSeparator } from '../composables/keyKinds';
import DropIndexDialog from './DropIndexDialog.vue';
import { dropIndexItem, toggleIndexItem, type DropIndexTarget } from '../composables/dropIndex';
import { databaseRenameItem, renameItem, type RenameDialogTarget } from '../composables/rename';
import RenameDialog from './RenameDialog.vue';
import ConnectionProblemDialog from './ConnectionProblemDialog.vue';
import EnterpriseSignInDialog from './EnterpriseSignInDialog.vue';
import EnterpriseAccessDialog from './EnterpriseAccessDialog.vue';
import { ENTERPRISE_ENABLED, useEnterpriseStore } from '../stores/enterprise';
import { CONNECTION_OPTION, PROFILE_OPTION, type EnterpriseConnection, type EnterpriseProfile } from '../api/enterprise';
import { closeOpenedFile, pickAndOpen, saveOpenedFile } from '../composables/openFiles';
import { profilesApply } from '../composables/formatCode';
import { DEFAULT_PROFILE_ID, connectionProfileId, profileFor, setConnectionProfile, storedProfiles } from '../composables/formatProfiles';
import { codeObjects, foundFor, objectId, type CodeHit } from '../composables/explorerFilter';
import { invoke } from '@tauri-apps/api/core';
import { saveLiveSnapshot } from '../composables/schemaSnapshot';

// The explorer: user folders (clients, environments… nested at will) →
// connections → databases → Queries + the kinds of objects the driver
// declares → objects → columns. The tree is virtualized and built from the
// stores; expanding a node loads what's below it. Engines with a single
// namespace skip the database level. Connections and folders move by drag
// and drop or with "Mover a…".

type NodeType = 'group' | 'connection' | 'database' | 'schema' | 'folder' | 'queries' | 'object' | 'column' | 'query' | 'status'
  // "Migraciones" and its saved migrations.
  | 'migrations' | 'migration'
  // "Diagramas" and its saved ER diagrams.
  | 'diagrams' | 'diagram'
  // "Contextos": what the AI assistant gets in new chats.
  | 'contexts' | 'context'
  // A key database's search row, namespace folders and "Cargar más".
  | 'keysearch' | 'keyns' | 'keymore'
  // A tree folder's "Cargar más" (its next page of objects).
  | 'objmore'
  // "Administración": what the server runs on its own (jobs, schedules,
  // operators…), its kinds, their objects, the log and the system toggle.
  | 'management' | 'srvkind' | 'srvjob' | 'srvitem' | 'srvlog' | 'srvsystem' | 'srvnote'
  // A table's "Índices" folder and its indexes.
  | 'indexes' | 'index'
  // "Proyectos": the linked projects whose base is this database.
  | 'projects' | 'project'
  // The banner of a connection that couldn't connect ("Reintentar", "Ver qué pasa…").
  | 'connerr'
  // DBine Enterprise: a company connection, and a profile without access ("Solicitar acceso…").
  | 'entgroup' | 'entprofile';

interface TNode {
  id: string;
  label: string;
  type: NodeType;
  children?: TNode[];
  connectionId?: string;
  database?: string;
  kindId?: string;
  object?: DbObject;
  query?: SavedQuery;
  migration?: SavedMigration;
  diagram?: SavedDiagram;
  context?: SavedContext;
  /** "Administración": a job, its icon's state, a kind of scheduler object, one object. */
  job?: ServerJob;
  jobState?: JobState;
  schedKind?: SchedulerKind;
  schedItem?: SchedulerItem;
  /** A job or object that is switched off (shown dim). */
  off?: boolean;
  project?: ProjectInfo;
  /** A project's pending changes. */
  changes?: number;
  /** A saved migration's state (its status icon). */
  state?: SavedMigrationState;
  hint?: string;
  /** The hint's tooltip (a vector index's whole line). */
  hintTitle?: string;
  /** The hint shares the row with the name instead of giving way to it
   *  (a vector index's `HNSW · Coseno`). */
  hintKeep?: boolean;
  icon?: string;
  count?: number;
  status?: 'loading' | 'error' | 'empty';
  pk?: boolean;
  /** A foreign-key column: what it references (`dbo.clientes.id`). */
  fk?: string;
  /** An index's usage badge ("37%", "sin uso"). */
  badge?: UsageBadge | null;
  folder?: ConnectionFolder;
  color?: string | null;
  /** A key found by a key search: its type and time to live. */
  key?: KeyEntry;
  /** A namespace folder's prefix (`user:1:`). */
  prefix?: string;
  /** A kind folder (or its "Cargar más"): which objects it reads, page by page. */
  spec?: FolderSpec;
  /** The schema a schema node, or a kind folder inside one, stands for. */
  schema?: string;
  /** Flat mode: an object's non-default schema, shown dim before its name. */
  qualifier?: string;
  /** The filter with "En el código" found the text in its definition: the
   *  first matching line (the row's tooltip). */
  codeLine?: string;
  /** DBine Enterprise: the company connection and profile behind the node. */
  ent?: { connection: EnterpriseConnection; profile?: EnterpriseProfile };
}

const conns = useConnectionsStore();
const ent = useEnterpriseStore();
if (ENTERPRISE_ENABLED) void ent.init();
/** Which connections the explorer shows: the user's own, or the company's
 *  (DBine Enterprise, once signed in). */
const scope = ref<'local' | 'enterprise'>(readJson<'local' | 'enterprise'>('dbine.explorerScope', 'local'));
watch(scope, (v) => writeJson('dbine.explorerScope', v));
const showEnterprise = computed(() => ent.signedIn && scope.value === 'enterprise');
/** The user's own connections: the company's live in the Enterprise tab. */
const localList = computed(() => conns.list.filter((c) => !c.managed));
const tabs = useTabsStore();
const ui = useUiStore();
const projects = useProjectsStore();
void projects.load();
const { t } = useTranslation();

const DEFAULT_SCHEMAS = new Set(['dbo', 'public', 'main']);

function status(parent: string, s: 'loading' | 'error' | 'empty', label: string): TNode {
  return { id: `x:${parent}`, label, type: 'status', status: s };
}

/** The "Contextos" node of a database, or of the whole connection (`db` ''). */
function contextsNode(c: SavedConnection, db: string): TNode {
  const items = (conns.contexts[c.id]?.items ?? []).filter((x) => x.database === db);
  const id = `xs:${c.id}:${db}`;
  return {
    id, label: t('explorer:tree.contexts'), type: 'contexts', connectionId: c.id, database: db, count: items.length,
    children: items.length
      ? items.map((x) => ({
        id: `xc:${x.id}`, label: x.name, type: 'context' as const, connectionId: c.id, database: db, context: x,
        hint: x.active ? undefined : t('ai:contexts.off'),
      }))
      : [status(id, 'empty', t('explorer:tree.noContexts'))],
  };
}

function databaseChildren(c: SavedConnection, d: DriverInfo, db: string, parentId: string): TNode[] {
  const k = dbKey(c.id, db);
  const objs = conns.objects[k];
  const queries = conns.queries[k]?.items ?? [];
  const qid = `qs:${c.id}:${db}`;
  const out: TNode[] = [{
    id: qid, label: t('explorer:tree.queries'), type: 'queries', connectionId: c.id, database: db, count: queries.length,
    children: queries.length
      ? queries.map((q) => ({ id: `q:${q.id}`, label: q.name, type: 'query' as const, connectionId: c.id, database: db, query: q }))
      : [status(qid, 'empty', t('explorer:tree.noQueries'))],
  }];
  // Saved ER diagrams of this database.
  const diagrams = conns.diagrams[k]?.items ?? [];
  const gid = `dgs:${c.id}:${db}`;
  out.push({
    id: gid, label: t('explorer:tree.diagrams'), type: 'diagrams', connectionId: c.id, database: db, count: diagrams.length,
    children: diagrams.length
      ? diagrams.map((g) => ({ id: `dg:${g.id}`, label: g.name, type: 'diagram' as const, connectionId: c.id, database: db, diagram: g }))
      : [status(gid, 'empty', t('explorer:tree.noDiagrams'))],
  });
  // Linked projects (git repos of scripts) whose base is this database.
  const linked = projects.projectsFor(c.id, db);
  const pid = `ps:${c.id}:${db}`;
  out.push({
    id: pid, label: t('explorer:tree.projects'), type: 'projects', connectionId: c.id, database: db, count: linked.length,
    children: linked.length
      ? linked.map((p) => {
        const st = projects.status[p.id]?.data;
        const branch = st?.detached ? (st.head ?? '') : st?.branch;
        return {
          id: `p:${c.id}:${db}:${p.id}`, label: p.name, type: 'project' as const, connectionId: c.id, database: db, project: p,
          hint: branch ? `⎇ ${branch}` : undefined, changes: st?.changes.length || undefined,
        };
      })
      : [status(pid, 'empty', t('explorer:tree.noProjects'))],
  });
  // Migrations started from this database (never listed under the target).
  const migrations = conns.migrations[k]?.items ?? [];
  const mid = `ms:${c.id}:${db}`;
  out.push({
    id: mid, label: t('explorer:tree.migrations'), type: 'migrations', connectionId: c.id, database: db, count: migrations.length,
    children: migrations.length
      ? migrations.map((m) => ({
        id: `m:${m.id}`, label: m.name, type: 'migration' as const, connectionId: c.id, database: db, migration: m,
        state: savedMigrationState(m, conns.migrationRuns),
      }))
      : [status(mid, 'empty', t('explorer:tree.noMigrations'))],
  });
  out.push(contextsNode(c, db));
  if (d.key_search) {
    if (!objs || objs.status === 'loading') return [...out, status(parentId, 'loading', t('common:loading'))];
    if (objs.status === 'error') return [...out, status(parentId, 'error', objs.error ?? t('common:error'))];
    const kind = d.object_kinds[0];
    const fid = `f:${c.id}:${db}:${kind?.id ?? 'key'}`;
    const b = conns.keys[k];
    out.push({
      id: fid, label: kind ? tb(kind.label) : t('explorer:tree.keys'), type: 'folder', connectionId: c.id, database: db, kindId: kind?.id ?? 'key',
      count: b?.items.length, hint: b?.total != null && b.total !== b.items.length ? t('explorer:tree.ofTotal', { total: num(b.total) }) : undefined,
      children: keyChildren(c, db, d.key_search, b, fid, kind?.has_columns ?? false),
    });
    // Its other kinds (Redis' search indexes): listed, not searched. Their
    // folder shows with none yet (its menu has the kind's templates), and
    // says so when they couldn't be read.
    for (const f of otherKindFolders(d.object_kinds, conns.otherKinds[k])) {
      const id = `f:${c.id}:${db}:${f.kind.id}`;
      const create = d.create_templates.some((x) => x.kind === f.kind.id);
      out.push({
        id, label: tb(f.kind.label), type: 'folder', connectionId: c.id, database: db, kindId: f.kind.id, count: f.count,
        children: f.status === 'loading'
          ? [status(id, 'loading', t('common:loading'))]
          : f.status === 'error'
            ? [status(id, 'error', f.error ?? t('common:error'))]
            : f.status === 'empty'
              ? [status(id, 'empty', create ? t('explorer:tree.noObjectsCreate') : t('explorer:tree.noSchemaObjects'))]
              : f.items.map((o) => objectNode(c, db, o, f.kind.has_columns)),
      });
    }
    return out;
  }
  // The tree reads by folder, never the whole database: the schemas first
  // (from the server's list), then each kind folder's own pages when opened.
  const lv = conns.levels[k];
  if (!lv || lv.status === 'loading') return [...out, status(parentId, 'loading', t('common:loading'))];
  if (lv.status === 'error') return [...out, status(parentId, 'error', lv.error ?? t('common:error'))];
  const { schemas, rank } = schemasOf(c, d, [], lv.items);
  const pageBase = (schema: string | null): FolderSpec => ({ schema, kind: null });
  if (schemas && groupBySchema.value) {
    // One node per schema, its kind folders inside; objects without a
    // schema (when the driver has some) stay at the database level.
    for (const s of schemas) {
      out.push({
        id: `s:${c.id}:${db}:${s}`, label: s, type: 'schema', connectionId: c.id, database: db, schema: s,
        children: kindFolders(c, d, db, pageBase(s), 'none', rank),
      });
    }
    out.push(...looseFolders(c, d, db, conns.objectFolders[folderKey(c.id, db, LOOSE)], rank));
    return out;
  }
  // Flat (no schema list, or grouping off): each kind across schemas, the
  // schema before each name when there are several.
  out.push(...kindFolders(c, d, db, pageBase(null), schemas ? 'qualify' : 'hint', rank));
  return out;
}

/** Objects without a schema on an engine with schemas: what their folder's
 *  first page brought, by kind, at the database level. */
const LOOSE: FolderSpec = { schema: null, noSchema: true, kind: null };
function looseFolders(c: SavedConnection, d: DriverInfo, db: string, loose: FolderLoad | undefined, rank: SchemaRank): TNode[] {
  const out: TNode[] = [];
  // With the filter on, also what it found without a schema.
  const all = [...(loose?.items ?? []), ...filterFound(c.id, db, LOOSE, loose?.items ?? [])];
  const kinds = [...new Set(all.map((o) => o.kind))];
  for (const kind of kinds) {
    const info = d.object_kinds.find((x) => x.id === kind);
    const items = all.filter((o) => o.kind === kind);
    const id = `f:${c.id}:${db}:__loose:${kind}`;
    out.push({
      id, label: info ? tb(info.label) : t('explorer:tree.others'), type: 'folder', connectionId: c.id, database: db, kindId: info ? kind : undefined, count: items.length,
      children: items.map((o) => objectNode(c, db, o, info?.has_columns ?? false, 'hint', rank)),
    });
  }
  if (loose?.next) out.push({ id: `fm:${c.id}:${db}:__loose`, label: t('explorer:tree.loadMore'), type: 'objmore', connectionId: c.id, database: db, spec: LOOSE });
  return out;
}

/** The kind folders (Tablas, Vistas…) of a schema (or of every schema,
 *  `base.schema` null): every kind the driver declares, each loading its own
 *  pages when opened (whether it's empty can't be known before), then
 *  "Otros" once its first page found kinds the driver doesn't declare.
 *  Inside a schema node their ids carry the schema. */
function kindFolders(c: SavedConnection, d: DriverInfo, db: string, base: FolderSpec, show: SchemaShow, rank: SchemaRank): TNode[] {
  const out = d.object_kinds.map((kind) => folderNode(c, db, { ...base, kind: kind.id }, tb(kind.label), kind.id, kind.has_columns, show, rank));
  const other: FolderSpec = { ...base, kind: null, other: d.object_kinds.map((k) => k.id) };
  if (conns.objectFolders[folderKey(c.id, db, other)]?.items.length || filterFound(c.id, db, other, []).length) {
    out.push(folderNode(c, db, other, t('explorer:tree.others'), undefined, false, show, rank));
  }
  return out;
}

/** A kind folder: what its pages brought so far, "Cargar más" while more
 *  remain; loading, an error or "Sin objetos" until then. */
function folderNode(
  c: SavedConnection, db: string, spec: FolderSpec, label: string, kindId: string | undefined, hasColumns: boolean, show: SchemaShow, rank: SchemaRank,
): TNode {
  const at = spec.schema == null ? `f:${c.id}:${db}` : `f:${c.id}:${db}:${spec.schema}`;
  const id = `${at}:${spec.other ? '__other' : spec.kind}`;
  const st = conns.objectFolders[folderKey(c.id, db, spec)];
  const node: TNode = {
    id, label, type: 'folder', connectionId: c.id, database: db, kindId, schema: spec.schema ?? undefined, spec,
    count: st?.items.length || undefined, hint: st?.next ? '+' : undefined,
  };
  // With the filter on, what it found for this folder beyond what's loaded
  // (or before it's opened): the filter then shows the folder with them.
  const found = filterFound(c.id, db, spec, st?.items ?? []).map((o) => objectNode(c, db, o, hasColumns, show, rank));
  if (!st || st.status === 'loading') node.children = [...found, status(id, 'loading', t('common:loading'))];
  else if (st.status === 'error') node.children = [...found, status(id, 'error', st.error ?? t('common:error'))];
  else if (!st.items.length) node.children = found.length ? found : [status(id, 'empty', t('explorer:tree.noSchemaObjects'))];
  else {
    node.children = [...st.items.map((o) => objectNode(c, db, o, hasColumns, show, rank)), ...found];
    if (st.next) node.children.push({ id: `fm:${id}`, label: t('explorer:tree.loadMore'), type: 'objmore', connectionId: c.id, database: db, spec, status: st.more ? 'loading' : undefined });
  }
  return node;
}

// -- schemas -------------------------------------------------------------------------------
// With "Agrupar por esquema" on, a database whose objects span several
// schemas gets a level per schema (as in SSMS); off, one list with the
// schema before each name. A single schema (or none) needs neither.
const settings = useSettingsStore();
const groupBySchema = computed(() => settings.get<boolean>('explorer.groupBySchema', true));
/** Schemas the engines keep for themselves: listed last. */
const SYSTEM_SCHEMAS = new Set([
  'sys', 'information_schema', 'pg_catalog', 'pg_toast', 'guest',
  'sysibm', 'syscat', 'sysstat', 'sysfun', 'sysproc', 'systools', 'system',
]);
/** How an object shows its schema: as a hint (today's single-schema look),
 *  not at all (inside its schema node), or before its name (flat mode). */
type SchemaShow = 'hint' | 'none' | 'qualify';
/** Hoisted: localeCompare with options builds a collator on every call. */
const byName = new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' }).compare;
/** A database's schemas → 0 default, 1 user, 2 system. Built once per
 *  tree build (driverOf walks reactive arrays: too slow per object). */
type SchemaRank = Map<string, number>;

/** The schemas of a database, in tree order (the default one first, then
 *  by name, the system ones last) or null when there aren't several (the
 *  tree then looks as it always did), and each one's rank. They're those the
 *  objects span plus, when the driver lists them (`listed`), every listed
 *  one, empty or not, except empty system schemas. Defaults match
 *  case-insensitively (PUBLIC in Snowflake/H2); engines without a fixed
 *  default (Oracle, DB2) default to the user's own schema. */
function schemasOf(c: SavedConnection, d: DriverInfo, objs: DbObject[], listed?: SchemaInfo[] | null): { schemas: string[] | null; rank: SchemaRank } {
  const rank: SchemaRank = new Map();
  const system = new Set(listed?.filter((s) => s.system).map((s) => s.name));
  let defaults: Set<string> | null = null;
  const add = (s: string) => {
    if (rank.has(s)) return;
    if (!defaults) {
      defaults = new Set(DEFAULT_SCHEMAS);
      const own = d.has_schemas ? dialectSchema(d) ?? c.config.username : null;
      if (own) defaults.add(own.toLowerCase());
    }
    const l = s.toLowerCase();
    rank.set(s, defaults.has(l) ? 0 : SYSTEM_SCHEMAS.has(l) || system.has(s) ? 2 : 1);
  };
  for (const o of objs) if (o.schema != null) add(o.schema);
  // Listed after the objects: a system schema only shows when it has some.
  for (const s of listed ?? []) if (!s.system) add(s.name);
  const schemas = rank.size > 1 ? [...rank.keys()].sort((a, b) => rank.get(a)! - rank.get(b)! || byName(a, b)) : null;
  return { schemas, rank };
}
/** The schema nodes a loaded database shows right now (none: null). */
function schemaLevel(connectionId: string, db: string): string[] | null {
  const c = conns.byId(connectionId);
  const d = conns.driverOf(connectionId);
  const lv = conns.levels[dbKey(connectionId, db)];
  if (!groupBySchema.value || !c || !d || d.key_search || !lv?.items) return null;
  return schemasOf(c, d, [], lv.items).schemas;
}

// -- key databases (Redis, etcd) -----------------------------------------------------------
// Their keys aren't listed: the folder holds a search row, the keys found so
// far nested by the engine's separator, and "Cargar más" while the search
// has more to give.
const num = (n: number) => n.toLocaleString(locale());

function keyChildren(c: SavedConnection, db: string, ks: KeySearch, b: KeyBrowse | undefined, fid: string, hasColumns: boolean): TNode[] {
  const rows: TNode[] = [{ id: `ks:${fid}`, label: b?.pattern ?? '', type: 'keysearch', connectionId: c.id, database: db }];
  if (!b) return [...rows, status(fid, 'loading', t('explorer:tree.searching'))];
  rows.push(...groupKeys(c, db, b.items, ks.separator, '', hasColumns));
  const searching = !!(b.pattern || b.keyType);
  if (b.status === 'loading') {
    rows.push(status(`${fid}:tail`, 'loading', b.scanned && searching ? t('explorer:tree.searchingScanned', { scanned: num(b.scanned) }) : t('explorer:tree.searching')));
  } else if (b.status === 'error') {
    rows.push(status(`${fid}:tail`, 'error', b.error ?? t('common:error')));
  } else if (b.cursor) {
    rows.push({ id: `km:${fid}`, label: t('explorer:tree.loadMore'), type: 'keymore', connectionId: c.id, database: db, hint: progress(b) });
  } else if (!b.items.length) {
    rows.push(status(`${fid}:tail`, 'empty', searching ? t('explorer:tree.noKeyMatch') : t('explorer:tree.noKeys')));
  }
  return rows;
}

/** "500 de 1.284.330", or how far a selective search got. */
function progress(b: KeyBrowse): string {
  if (b.pattern || b.keyType) {
    const vars = { found: num(b.items.length), scanned: num(b.scanned), total: b.total != null ? num(b.total) : '' };
    return b.total != null ? t('explorer:tree.progressSearchOf', vars) : t('explorer:tree.progressSearch', vars);
  }
  return b.total != null
    ? t('explorer:tree.progressOf', { loaded: num(b.items.length), total: num(b.total) })
    : t('explorer:tree.progressLoaded', { loaded: num(b.items.length) });
}

/** Keys nested by the separator: `user:1:cart` under user › user:1. A
 *  prefix with a single key shows the key itself, not a folder. */
function groupKeys(c: SavedConnection, db: string, items: KeyEntry[], sep: string, prefix: string, hasColumns: boolean, depth = 0): TNode[] {
  const groups = new Map<string, KeyEntry[]>();
  const leaves: KeyEntry[] = [];
  for (const it of items) {
    const i = sep && depth < 16 ? it.name.indexOf(sep, prefix.length) : -1;
    if (i < 0) { leaves.push(it); continue; }
    const seg = it.name.slice(prefix.length, i);
    const list = groups.get(seg);
    if (list) list.push(it);
    else groups.set(seg, [it]);
  }
  const folders: TNode[] = [];
  for (const seg of [...groups.keys()].sort(byName)) {
    const list = groups.get(seg)!;
    if (list.length === 1) { leaves.push(list[0]); continue; }
    const p = `${prefix}${seg}${sep}`;
    folders.push({
      id: `kn:${c.id}:${db}:${p}`, label: seg || sep, type: 'keyns', connectionId: c.id, database: db, prefix: p, count: list.length,
      children: groupKeys(c, db, list, sep, p, hasColumns, depth + 1),
    });
  }
  leaves.sort((a, b) => byName(a.name, b.name));
  return [...folders, ...leaves.map((e) => keyNode(c, db, e, hasColumns))];
}

function keyNode(c: SavedConnection, db: string, e: KeyEntry, hasColumns: boolean): TNode {
  const node = objectNode(c, db, { kind: 'key', schema: null, name: e.name, parent: null }, hasColumns);
  node.key = e;
  node.hint = e.ttl_ms != null ? ttl(e.ttl_ms) : undefined;
  return node;
}

/** Time to live, short: 45 s, 12 min, 3 h, 5 d. */
function ttl(ms: number): string {
  const s = Math.round(ms / 1000);
  if (s < 60) return `TTL ${s} s`;
  if (s < 3600) return `TTL ${Math.round(s / 60)} min`;
  if (s < 86400) return `TTL ${Math.round(s / 3600)} h`;
  return `TTL ${Math.round(s / 86400)} d`;
}

const TYPE_TAGS: Record<string, string> = { string: 'STR', hash: 'HASH', list: 'LIST', set: 'SET', zset: 'ZSET', stream: 'STRM', json: 'JSON' };
const typeTag = (t: string) => TYPE_TAGS[t] ?? t.slice(0, 4).toUpperCase();

/** The search that shows only a namespace folder's keys. */
function searchIn(n: TNode) {
  const ks = conns.driverOf(n.connectionId!)?.key_search;
  if (!ks || !n.prefix) return;
  let pattern = n.prefix;
  if (ks.syntax === 'glob') {
    pattern = `${n.prefix.replace(/[*?[\]\\]/g, '\\$&')}*`;
  } else {
    // etcd searches below the connection's own prefix.
    const own = conns.byId(n.connectionId!)?.config.options?.prefix ?? '';
    if (own && pattern.startsWith(own)) pattern = pattern.slice(own.length);
  }
  const b = conns.keys[dbKey(n.connectionId!, n.database ?? '')];
  conns.searchKeys(n.connectionId!, n.database ?? '', pattern, b?.keyType ?? '');
}

function objectNode(c: SavedConnection, db: string, o: DbObject, hasColumns: boolean, show: SchemaShow = 'hint', rank?: SchemaRank): TNode {
  const id = `o:${c.id}:${db}:${o.kind}:${o.schema ?? ''}:${o.name}`;
  const own = show !== 'none' && o.schema && rank?.get(o.schema) !== 0 ? o.schema : undefined;
  const node: TNode = {
    id, label: o.name, type: 'object', connectionId: c.id, database: db, object: o, kindId: o.kind,
    hint: o.parent ?? (show === 'hint' ? own : undefined),
    qualifier: show === 'qualify' ? own : undefined,
    icon: KIND_ICONS[o.kind] ?? 'document',
    codeLine: codeLineOf(c.id, db, o),
  };
  if (hasColumns) {
    const cols = conns.columns[objKey(c.id, db, o.schema, o.name)];
    const usage = indexesShown(c.id, o) ? indexUsageEntry(c.id, db, o) : undefined;
    const fks = foreignKeyColumns(usage?.report);
    node.children = !cols || cols.status === 'loading'
      ? [status(id, 'loading', t('common:loading'))]
      : cols.status === 'error'
        ? [status(id, 'error', cols.error ?? t('common:error'))]
        : cols.items.length
          ? cols.items.map((col) => ({
            id: `col:${id}:${col.name}`, label: col.name, type: 'column' as const, hint: col.data_type, pk: col.primary_key, fk: fks.get(col.name),
            connectionId: c.id, database: db, object: o,
          }))
          : [status(id, 'empty', t('explorer:tree.noColumns'))];
    if (indexesShown(c.id, o) && cols && cols.status !== 'loading' && cols.status !== 'error') node.children.push(indexesNode(c, db, o, id));
  }
  return node;
}

/** Tables of engines that report their indexes' usage (SQL Server…). */
function indexesShown(connectionId: string, o: DbObject): boolean {
  // Tables, document collections, graph labels / relationship types and
  // OrientDB's vertex / edge classes.
  return ['table', 'collection', 'label', 'relationship', 'vertex', 'edge'].includes(o.kind) && !!conns.driverOf(connectionId)?.supports_index_usage;
}

/** The "Índices" folder below a table's columns. */
function indexesNode(c: SavedConnection, db: string, o: DbObject, parentId: string): TNode {
  const id = `ixs:${parentId}`;
  const usage = indexUsageEntry(c.id, db, o);
  const list = usage?.report?.indexes ?? [];
  return {
    id, label: t('explorer:indexes.folder'), type: 'indexes', connectionId: c.id, database: db, object: o,
    count: usage?.status === 'ready' ? list.length : undefined,
    children: !usage || (usage.status === 'loading' && !usage.report)
      ? [status(id, 'loading', t('common:loading'))]
      : usage.status === 'error'
        ? [status(id, 'error', usage.error ?? t('common:error'))]
        : list.length
          ? list.map((i) => {
            // A vector index: its kind with its distance (`HNSW · Coseno`), the rest on hover.
            const v = indexVector(c.id, db, o, i);
            return {
              id: `ix:${id}:${i.name}`, label: i.name, type: 'index' as const, connectionId: c.id, database: db, object: o,
              hint: vectorTag(indexTag(i), v), badge: usageBadge(i, usage?.report),
              hintTitle: v ? t('vectors:index.summary', { text: vectorLine(v) || '—' }) : undefined, hintKeep: !!v,
            };
          })
          : [status(id, 'empty', t('explorer:indexes.none'))],
  };
}

/** The connection's "Administración" node, where its engine has jobs. */
function managementOf(c: SavedConnection): TNode[] {
  const n = managementNode(c);
  return n ? [n as TNode] : [];
}

function connectionNode(c: SavedConnection): TNode {
    const id = `c:${c.id}`;
    const d = conns.driver(c.config.driver);
    const node: TNode = { id, label: c.name, type: 'connection', connectionId: c.id, hint: d?.name ?? c.config.driver };
    const live = conns.live[c.id];
    if (!d) node.children = [status(id, 'error', t('explorer:tree.driverUnavailable', { driver: c.config.driver }))];
    // While connecting, last time's databases (the explorer cache) show and
    // open at once, the connection saying "Conectando…"; without them, only
    // that. If the connect fails, only the banner.
    else if (!live || (live.status === 'connecting' && !live.databases.length)) {
      const label = live ? (conns.downloadNote(d.id) ?? t('explorer:tree.connecting')) : t('explorer:tree.expandToConnect');
      node.children = [status(id, 'loading', label)];
    }
    else if (live.status === 'error') {
      node.children = [{ id: `x:${id}:connerr`, label: bannerText(live.error, live.detail?.kind), type: 'connerr', connectionId: c.id }];
    }
    else if (!d.databases_label) node.children = [...databaseChildren(c, d, live.databases[0] ?? '', id), ...managementOf(c)];
    else {
      node.children = live.databases.map((db) => {
        const did = `d:${c.id}:${db}`;
        const loaded = levelOf(c.id, db);
        return {
          id: did, label: db, type: 'database' as const, connectionId: c.id, database: db,
          hint: loaded?.status === 'stale' ? t('explorer:tree.refreshing') : db === live.defaultDatabase ? t('explorer:tree.defaultDatabase') : undefined,
          children: loaded ? databaseChildren(c, d, db, did) : [status(did, 'loading', t('common:loading'))],
        };
      });
      if (!node.children.length) node.children = [status(id, 'empty', t('explorer:tree.noDatabases'))];
      // What applies to every database of the connection.
      node.children.unshift(contextsNode(c, ''));
      node.children.push(...managementOf(c));
    }
    if (live?.status === 'connecting' && node.children?.length && live.databases.length) node.hint = conns.downloadNote(d!.id) ?? t('explorer:tree.connecting');
    return node;
}

/** A message's first line (the banner row has room for one). */
function firstLine(s: string): string {
  return s.split('\n').find((l) => l.trim())?.trim() ?? s;
}

/** The banner's text: what kind of failure it was, when the backend could
 *  tell; else the message's first line (the whole message is its tooltip). */
function bannerText(error: string | null, kind?: string): string {
  if (kind && kind !== 'unknown') return t(`connection:problem.kind.${kind}.title`);
  return firstLine(error ?? t('common:error'));
}

/** "Reintentar", Connect and Refresh: connect now, and reload what's
 *  expanded below it. */
async function retryConnect(connectionId: string) {
  if (await conns.reconnect(connectionId)) reloadExpanded(connectionId);
}

/** "Desconectar": asks first while a tab of it has an open transaction or
 *  a statement running. */
async function disconnect(connectionId: string) {
  if (await confirmDisconnect(connectionId)) await conns.disconnect(connectionId);
}

/** "Ver qué pasa…": the connection whose failure ConnectionProblemDialog explains. */
const problemFor = ref<string | null>(null);
function explainError(connectionId: string) {
  problemFor.value = connectionId;
}

/** Folders under `parent` (then their connections), recursively. */
function folderLevel(parent: string | null): TNode[] {
  return conns.folders
    .filter((f) => (f.parent_id ?? null) === parent)
    .map((f) => {
      const id = `g:${f.id}`;
      const children = [...folderLevel(f.id), ...localList.value.filter((c) => c.folder_id === f.id).map(connectionNode)];
      return {
        id, label: f.name, type: 'group' as const, folder: f, color: f.color,
        count: countConnections(f.id),
        children: children.length ? children : [status(id, 'empty', t('explorer:tree.emptyFolder'))],
      };
    });
}
function countConnections(folderId: string): number {
  return localList.value.filter((c) => c.folder_id === folderId).length +
    conns.folders.filter((f) => f.parent_id === folderId).reduce((n, f) => n + countConnections(f.id), 0);
}

const data = computed<TNode[]>(() => {
  if (showEnterprise.value) return enterpriseTree();
  const known = new Set(conns.folders.map((f) => f.id));
  return [
    ...folderLevel(null),
    // Top level, plus any whose folder no longer exists.
    ...localList.value.filter((c) => !c.folder_id || !known.has(c.folder_id)).map(connectionNode),
  ];
});

/** The company's connections: each with its profiles, the ones with access
 *  as connections to open, the rest to request. Nothing here moves or
 *  changes: the company decides it. */
function enterpriseTree(): TNode[] {
  const managed = conns.list.filter((c) => c.managed);
  return ent.connections.map((ec) => {
    const gid = `eg:${ec.id}`;
    const children: TNode[] = ec.profiles.map((p) => {
      const row = managed.find((c) => c.config.options?.[PROFILE_OPTION] === p.id && c.config.options?.[CONNECTION_OPTION] === ec.id);
      if (p.access && row) {
        const node = connectionNode(row);
        node.label = p.name;
        node.ent = { connection: ec, profile: p };
        return node;
      }
      return {
        id: `ep:${p.id}`, label: p.name, type: 'entprofile' as const, ent: { connection: ec, profile: p },
        hint: p.pending_request ? t('enterprise:tree.pending') : t('enterprise:tree.requestAccess'),
      };
    });
    return { id: gid, label: ec.name, type: 'entgroup' as const, ent: { connection: ec }, children };
  });
}

/** "hasta 18:30", "sin vencimiento": how long a company profile's access lasts. */
function accessUntil(p?: EnterpriseProfile): string | null {
  if (!p?.access) return null;
  if (!p.access.until) return t('enterprise:noExpiry');
  const d = new Date(p.access.until);
  const sameDay = d.toDateString() === new Date().toDateString();
  return t('enterprise:tree.until', { when: d.toLocaleString(locale(), sameDay ? { timeStyle: 'short' } : { dateStyle: 'short', timeStyle: 'short' }) });
}

// -- expansion ---------------------------------------------------------------------------
// el-tree-v2 falls back to `default-expanded-keys` whenever `data` changes
// (every load, every save), so the expanded set lives here.
// Open folders are remembered across launches (connections aren't: opening
// one connects).
const expanded = ref<string[]>(readJson<string[]>('dbine.openFolders', []));

// "Administración" nodes (docs/server-jobs.md): a connection's jobs are read
// when its node is open and the connection is up (also after a restart that
// kept it open), then every minute while it stays open. Closed nodes never
// connect.
const serverJobs = useServerJobsStore();
const openManagementIds = () => expanded.value.filter((id) => id.startsWith('mg:')).map((id) => id.slice(3));
watch(
  [() => openManagementIds().join(), () => conns.list.map((c) => `${c.id}:${conns.live[c.id]?.status}`).join()],
  () => {
    for (const cid of openManagementIds()) {
      if (conns.isConnected(cid) && !serverJobs.entries[cid]?.at && !serverJobs.entries[cid]?.loading) void serverJobs.load(cid);
    }
  },
  { immediate: true },
);
let jobsTimer: ReturnType<typeof setInterval> | undefined;
onMounted(() => {
  jobsTimer = setInterval(() => {
    for (const cid of openManagementIds()) if (conns.isConnected(cid)) void serverJobs.load(cid, { auto: true });
  }, 60_000);
});
onBeforeUnmount(() => clearInterval(jobsTimer));
// "Jobs del servidor" on a connection (its menu, the command palette): open
// its node, with the folders above it.
watch(() => serverJobs.focus?.seq, () => {
  const cid = serverJobs.focus?.connectionId;
  if (!cid) return;
  const c = conns.byId(cid);
  const path = [`c:${cid}`, `mg:${cid}`];
  if (c?.folder_id) {
    let f = conns.folders.find((x) => x.id === c.folder_id);
    while (f) {
      path.unshift(`g:${f.id}`);
      f = conns.folders.find((x) => x.id === f!.parent_id);
    }
  }
  expanded.value = [...new Set([...expanded.value, ...path])];
  void conns.ensureConnected(cid, { auto: true }).then((ok) => { if (ok) void serverJobs.load(cid); });
});
// The company's connections open with their profiles in sight.
watch(() => [showEnterprise.value, ent.connections.length] as const, ([on]) => {
  if (!on) return;
  const ids = ent.connections.map((c) => `eg:${c.id}`).filter((id) => !expanded.value.includes(id));
  if (ids.length) expanded.value = [...expanded.value, ...ids];
}, { immediate: true });

watch(expanded, (keys) => writeJson('dbine.openFolders', keys.filter((k) => k.startsWith('g:'))));

function onCollapse(n: TNode) {
  // Drop the node and everything below it, or re-expanding a child would
  // reopen its ancestors on the next data change.
  const gone = new Set<string>();
  const walk = (x: TNode) => { gone.add(x.id); x.children?.forEach(walk); };
  walk(n);
  expanded.value = expanded.value.filter((k) => !gone.has(k));
}

// -- loading on expand ----------------------------------------------------------------
async function onExpand(n: TNode) {
  if (!expanded.value.includes(n.id)) expanded.value = [...expanded.value, n.id];
  if (n.type === 'connection' && n.connectionId) {
    const id = n.connectionId;
    const d = conns.driverOf(id);
    // A connection that failed isn't retried here: its banner shows, and
    // "Reintentar" tries again.
    const connected = conns.ensureConnected(id, { auto: true });
    // Engines with a single namespace: its objects, the cache's at once
    // (while connecting too), then the server's.
    if (d && !d.databases_label && !conns.isConnected(id)) {
      await conns.cachedDatabases(id);
      const only = conns.live[id]?.databases[0];
      if (only !== undefined && conns.live[id]?.status === 'connecting') loadDatabase(id, only);
    }
    if (!(await connected)) return;
    conns.loadContexts(id);
    if (d && !d.databases_label) loadDatabase(id, conns.live[id]?.databases[0] ?? '');
  } else if (n.type === 'management' && n.connectionId) {
    void serverJobs.load(n.connectionId);
  } else if (n.type === 'srvkind' && n.connectionId && n.schedKind && n.schedKind.key !== 'job') {
    if (!serverJobs.scheduler[n.connectionId]?.items[n.schedKind.key]?.list) void serverJobs.loadItems(n.connectionId, n.schedKind.key);
  } else if (n.type === 'database' && n.connectionId) {
    loadDatabase(n.connectionId, n.database ?? '');
  } else if (n.type === 'schema' && n.connectionId && n.schema != null) {
    probeOthers(n.connectionId, n.database ?? '', n.schema);
  } else if (n.type === 'folder' && n.spec && n.connectionId) {
    void conns.loadFolder(n.connectionId, n.database ?? '', n.spec);
  } else if (n.type === 'object' && n.object && n.connectionId) {
    conns.loadColumns(n.connectionId, n.database ?? '', n.object, false, { tree: true });
    // The indexes and foreign keys load with the columns.
    if (indexesShown(n.connectionId, n.object)) loadIndexUsage(n.connectionId, n.database ?? '', n.object, false, true);
  }
}
/** The tree's database level as loaded: a key database's key search, any
 *  other's schema list. */
function levelOf(connectionId: string, db: string): { status: string } | undefined {
  const k = dbKey(connectionId, db);
  return conns.driverOf(connectionId)?.key_search ? conns.objects[k] : conns.levels[k];
}
/** "Otros" of a schema (or of every schema, `schema` null): its first page,
 *  in the background; the folder shows only if it found something. */
function probeOthers(connectionId: string, db: string, schema: string | null) {
  const d = conns.driverOf(connectionId);
  if (!d || d.key_search) return;
  void conns.loadFolder(connectionId, db, { schema, kind: null, other: d.object_kinds.map((k) => k.id) });
}
/** Back in DBine: what's open and loaded is read again in the background
 *  when the server's answer is older than REREAD_MS, so changes made outside
 *  DBine show up without "Actualizar" (the store decides by age). */
function rereadOpen() {
  const ready = (l?: { status: string }) => l?.status === 'ready';
  for (const key of expanded.value) {
    const n = findNode(key);
    if (!n?.connectionId || !conns.isConnected(n.connectionId)) continue;
    const cid = n.connectionId;
    const db = n.database ?? '';
    if (n.type === 'connection') {
      const d = conns.driverOf(cid);
      const only = conns.live[cid]?.databases[0] ?? '';
      if (d && !d.databases_label && ready(levelOf(cid, only))) void conns.loadLevel(cid, only);
    } else if (n.type === 'database' && ready(levelOf(cid, db))) {
      void conns.loadLevel(cid, db);
    } else if (n.type === 'folder' && n.spec && ready(conns.objectFolders[folderKey(cid, db, n.spec)])) {
      void conns.loadFolder(cid, db, n.spec);
    } else if (n.type === 'object' && n.object && ready(conns.columns[objKey(cid, db, n.object.schema, n.object.name)])) {
      void conns.loadColumns(cid, db, n.object, false, { tree: true });
    }
  }
}
onMounted(() => window.addEventListener('focus', rereadOpen));
onBeforeUnmount(() => window.removeEventListener('focus', rereadOpen));
/** After a (re)connect: el-tree-v2 doesn't fire `node-expand` for nodes it
 *  restores open, so what's open below the connection and failed (or never
 *  loaded) loads again here. */
function reloadExpanded(connectionId: string) {
  for (const key of expanded.value) {
    const n = findNode(key);
    if (!n || n.connectionId !== connectionId) continue;
    const db = n.database ?? '';
    const failed = (l?: { status: string }) => !l || l.status === 'error';
    if (n.type === 'connection') {
      conns.loadContexts(connectionId);
      const d = conns.driverOf(connectionId);
      const only = conns.live[connectionId]?.databases[0] ?? '';
      if (d && !d.databases_label && failed(levelOf(connectionId, only))) loadDatabase(connectionId, only);
    } else if (n.type === 'database' && failed(levelOf(connectionId, db))) {
      loadDatabase(connectionId, db);
    } else if (n.type === 'folder' && n.spec && failed(conns.objectFolders[folderKey(connectionId, db, n.spec)])) {
      void conns.loadFolder(connectionId, db, n.spec);
    } else if (n.type === 'object' && n.object && failed(conns.columns[objKey(connectionId, db, n.object.schema, n.object.name)])) {
      conns.loadColumns(connectionId, db, n.object, false, { tree: true });
    }
  }
}
// A connect from anywhere (a query tab, the context menu…) reloads what's
// open and failed below that connection.
watch(
  () => Object.entries(conns.live).map(([id, l]) => `${id}:${l.status}`).join('|'),
  (now, before) => {
    const was = new Set((before ?? '').split('|'));
    for (const entry of now.split('|')) {
      if (!entry.endsWith(':connected') || was.has(entry)) continue;
      reloadExpanded(entry.slice(0, -':connected'.length));
    }
  },
);

function loadDatabase(connectionId: string, database: string, force = false) {
  // Its schema level (Refresh: everything loaded below it too); then, in
  // the background, the database-level "Otros" of a flat tree, or the
  // objects without a schema of a grouped one.
  const level = force ? conns.refreshDatabase(connectionId, database) : conns.loadLevel(connectionId, database);
  void level.then(() => {
    const d = conns.driverOf(connectionId);
    if (!d || d.key_search || conns.levels[dbKey(connectionId, database)]?.status !== 'ready') return;
    const c = conns.byId(connectionId);
    const grouped = !!c && groupBySchema.value && !!schemasOf(c, d, [], conns.levels[dbKey(connectionId, database)]?.items).schemas;
    if (grouped) void conns.loadFolder(connectionId, database, LOOSE);
    else probeOthers(connectionId, database, null);
  });
  conns.loadQueries(connectionId, database, force);
  conns.loadMigrations(connectionId, database, force);
  conns.loadDiagrams(connectionId, database, force);
  conns.loadPermissions(connectionId, database);
}

/** The item, disabled with the missing privilege as its tooltip when the
 *  login lacks it (the server would refuse the action anyway). */
function guarded(cid: string, db: string, action: keyof Permissions, item: MenuItem): MenuItem {
  const missing = conns.denied(cid, db, action);
  return missing ? { ...item, disabled: true, hint: t('common:noPermission', { missing }) } : item;
}

// -- clicks --------------------------------------------------------------------------------
function open(n: TNode, preview: boolean) {
  if (n.type === 'query' && n.query) tabs.openQuery(n.query, preview);
  if (n.type === 'migration' && n.migration) openSavedMigration(n.migration);
  if (n.type === 'diagram' && n.diagram) openSavedDiagram(n.diagram);
  if (n.type === 'context' && n.context) tabs.openContext(n.context);
  if (n.type === 'srvjob' && n.job && n.connectionId) tabs.openServerJob(n.connectionId, n.job.id, n.job.name);
  if (n.type === 'srvitem' && n.schedItem && n.schedKind && n.connectionId) tabs.openSchedulerObject(n.connectionId, n.schedKind.key, n.schedItem.id, n.schedItem.name);
  if (n.type === 'srvlog' && n.connectionId) tabs.openSchedulerLog(n.connectionId);
  if (n.type === 'object' && n.object && n.connectionId) {
    const kind = conns.driverOf(n.connectionId)?.object_kinds.find((k) => k.id === n.object!.kind);
    const view = kind && !kind.browsable ? (kind.has_definition ? 'definition' : 'structure') : 'data';
    tabs.openObject(n.connectionId, n.database ?? '', { kind: n.object.kind, schema: n.object.schema, name: n.object.name }, view, preview);
  }
}

/** "Vincular proyecto…" from a database: that database becomes its base. */
function linkProject(connectionId: string, database: string, mode: 'link' | 'clone') {
  projects.dialog = { kind: 'link', mode, binding: null, target: { connection_id: connectionId, database } };
}

// -- context menu -------------------------------------------------------------------------
const menu = ref<{ x: number; y: number; items: MenuItem[] } | null>(null);
/** "Clonar…": the table being cloned. */
const cloning = ref<{ connectionId: string; database: string; object: { kind: string; schema: string | null; name: string } } | null>(null);
/** "Mapa de embeddings…" open on a table. */
const vectorMapping = ref<{ connectionId: string; database: string; object: { kind: string; schema: string | null; name: string } } | null>(null);
/** "Búsqueda vectorial…" open on a table. */
const vectorSearching = ref<{ connectionId: string; database: string; object: { kind: string; schema: string | null; name: string } } | null>(null);
/** "Eliminar índice…": the index being dropped. */
const droppingIndex = ref<DropIndexTarget | null>(null);
const renaming = ref<RenameDialogTarget | null>(null);
const openRename = (x: RenameDialogTarget) => { renaming.value = x; };
/** "Nuevo esquema…" / "Borrar esquema…": the dialog open. */
/** The table "Generar datos de prueba" is open for. */
const generatingData = ref<{ connectionId: string; database: string; table: { kind: string; schema: string | null; name: string } } | null>(null);
/** The database "Propiedades" is open for. */
const dbProperties = ref<{ connectionId: string; database: string } | null>(null);
const schemaDialog = ref<{ connectionId: string; database: string; mode: 'create' | 'drop'; schema?: string } | null>(null);
/** Schemas can be created and dropped here: the engine has them and the connection isn't read-only. */
function schemasEditable(cid: string): boolean {
  const d = conns.driverOf(cid);
  return !!d?.has_schemas && !!d.schema_spec && !conns.byId(cid)?.config.read_only;
}
/** Kinds whose objects hold no rows of their own, and engines without tables to clone (see `check_cloneable` in Rust). */
const NOT_CLONEABLE = new Set(['view', 'materialized_view', 'stream', 'topic', 'virtual_table', 'alias', 'dictionary', 'source', 'file']);
/** `driver:kind` pairs one engine can't clone faithfully (`NOT_CLONEABLE_ON` in `clone_table/timeseries.rs`). */
const NOT_CLONEABLE_ON = new Set(['tdengine:supertable', 'tdengine:subtable', 'influxdb:measurement', 'influxdb3:measurement']);
function cloneable(d: DriverInfo | undefined, kind: { has_columns: boolean; browsable: boolean } | undefined, kindId: string): boolean {
  if (!d || !kind?.has_columns || !kind.browsable || NOT_CLONEABLE.has(kindId) || NOT_CLONEABLE_ON.has(`${d.id}:${kindId}`)) return false;
  // CouchDB: its documents are the whole database, not a table in it.
  return !['graph', 'key_value', 'streaming'].includes(d.family) && d.id !== 'couchdb';
}

function copy(text: string) {
  navigator.clipboard.writeText(text).then(() => ElMessage.success({ message: t('common:copied'), duration: 1200 }));
}

async function removeConnection(c: SavedConnection) {
  const ok = await confirmNative(
    t('explorer:confirm.deleteConnection', { name: c.name }),
    { title: t('explorer:confirm.deleteConnectionTitle'), okLabel: t('common:delete') },
  );
  if (!ok) return;
  await conns.remove(c.id);
  tabs.forgetConnections(new Set([c.id]));
}

/** "host:port" (or the file) of a connection, for "Copiar servidor". */
function serverText(c: SavedConnection): string {
  const d = conns.driver(c.config.driver);
  const port = c.config.port || d?.default_port || 0;
  return port ? `${c.config.host}:${port}` : c.config.host;
}

/** The schema new objects go to by default. */
function defaultSchema(connectionId: string): string | null {
  const d = conns.driverOf(connectionId);
  return d?.has_schemas ? dialectSchema(d) : null;
}
/** The fixed default schema of a dialect, if it has one. */
function dialectSchema(d: DriverInfo): string | null {
  return d.dialect === 'mssql' ? 'dbo' : d.dialect === 'postgres' ? 'public' : null;
}

/** Database-level actions (the database node, or the connection of engines
 *  with a single namespace). */
function dbItems(cid: string, db: string, items: MenuItem[]) {
  const d = conns.driverOf(cid);
  if (!d) return;
  if (d.designer) items.push({ label: `${tb(d.designer.label)}…`, action: () => tabs.openDesigner(cid, db, null) });
  for (const tpl of d.create_templates) items.push({ label: tb(tpl.label), action: () => newFromTemplate(cid, db, tpl, defaultSchema(cid)) });
  if (schemasEditable(cid)) {
    items.push(guarded(cid, db, 'create_schema', { label: t('schemas:menuNew'), action: () => { schemaDialog.value = { connectionId: cid, database: db, mode: 'create' }; } }));
  }
  items.push({ label: t('explorer:menu.databaseDiagram'), divided: true, action: () => tabs.openDiagram(cid, db) });
  if (d.supports_dependencies) items.push({ label: t('dependencies:lineageMenu'), action: () => tabs.openDatabaseLineage(cid, db, {}) });
  if (d.language === 'sql' || d.language === 'cql') items.push({ label: t('queryBuilder:menu'), action: () => tabs.openQueryBuilder(cid, db) });
  items.push({ label: t('dbDocs:menu'), action: () => openDbDocs(cid, db) });
  if (d.supports_profiler) items.push(guarded(cid, db, 'profiler', { label: t('explorer:menu.profiler'), action: () => tabs.openProfiler(cid, db) }));
  items.push({ label: t('explorer:menu.generateScript'), action: () => ui.openDbDialog('script', cid, db) });
  items.push({ label: t('explorer:menu.migrate'), action: () => newMigration(cid, db) });
  items.push({ label: t('explorer:menu.compareSchemas'), action: () => tabs.openCompare(cid, db) });
  items.push({ label: t('explorer:menu.saveSnapshot'), action: () => saveLiveSnapshot(cid, db) });
  items.push({ label: t('dataCompare:menu'), action: () => tabs.openDataCompare(cid, db, null) });
  if (d.capabilities.server_settings && d.databases_label) items.push({ label: t('configCompare:menu'), action: () => tabs.openConfigCompare(cid, db) });
  if (d.security) items.push({ label: t('security:menu'), action: () => tabs.openSecurity(cid, db) });
  items.push({ label: t('backups:menu'), action: () => tabs.openBackups(cid, db) });
  items.push({ label: t('explorer:menu.importData'), divided: true, action: () => ui.openDbDialog('import', cid, db) });
  items.push({ label: t('explorer:menu.runScriptFile'), action: () => ui.openDbDialog('run', cid, db) });
}

async function removeFolder(f: ConnectionFolder) {
  const n = countConnections(f.id);
  const ok = await confirmNative(
    t('explorer:confirm.deleteFolder', {
      name: f.name,
      detail: n ? t('explorer:confirm.deleteFolderMoves', { n }) : t('explorer:confirm.deleteFolderEmpty'),
    }),
    { title: t('explorer:confirm.deleteFolderTitle'), okLabel: t('common:delete') },
  );
  if (ok) await conns.deleteFolder(f.id);
}

/** "Quitar las bases de ejemplo": their connections, folder and files, for good. */
async function removeSamples() {
  const ok = await confirmNative(t('samples:confirm.remove'), { title: t('samples:confirm.removeTitle'), okLabel: t('common:delete') });
  if (!ok) return;
  for (const id of SAMPLE_CONNECTION_IDS) if (conns.live[id]) await disconnect(id);
  try {
    await samplesApi.remove();
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}

async function disconnectAll(folderId: string) {
  const inside = (fid: string | null): boolean => {
    for (let f = conns.folders.find((x) => x.id === fid), g = 0; f && g < 50; f = conns.folders.find((x) => x.id === f!.parent_id), g++) {
      if (f.id === folderId) return true;
    }
    return false;
  };
  for (const c of conns.list) if (inside(c.folder_id) && conns.live[c.id]) await disconnect(c.id);
}

/** How long a right click waits for the permission check before showing
 *  the menu (it's usually cached by then: databases check when they load). */
const PERMISSIONS_WAIT_MS = 400;

async function onContext(e: MouseEvent, n: TNode) {
  e.preventDefault();
  if (n.connectionId && (n.type === 'connection' || n.type === 'database')) {
    const d = conns.driverOf(n.connectionId);
    const dbs = n.type === 'database' ? [n.database ?? ''] : ['', ...(d && !d.databases_label ? [conns.live[n.connectionId]?.databases[0] ?? ''] : [])];
    const checks = Promise.all(dbs.map((db) => conns.loadPermissions(n.connectionId!, db)));
    await Promise.race([checks, new Promise((r) => setTimeout(r, PERMISSIONS_WAIT_MS))]);
  }
  // Several objects picked, and this is one of them: act on all of them.
  if (n.type === 'object' && picked.value.size > 1 && picked.value.has(n.id)) {
    const nodes = pickedNodes(n);
    const refs = nodes.map((x) => ({ kind: x.object!.kind, schema: x.object!.schema, name: x.object!.name }));
    menu.value = {
      x: e.clientX, y: e.clientY,
      items: [
        { label: t('explorer:menu.selectedObjects', { n: refs.length }), header: true },
        { label: t('explorer:menu.copyNames'), action: () => copy(refs.map((r) => (r.schema ? `${r.schema}.${r.name}` : r.name)).join('\n')) },
        { label: t('explorer:menu.deleteObjects', { n: refs.length }), danger: true, divided: true, action: () => { dropObjects(n.connectionId!, n.database ?? '', refs); picked.value = new Set(); } },
        { label: t('explorer:menu.clearSelection'), action: () => { picked.value = new Set(); } },
      ],
    };
    return;
  }
  // Several databases picked, and this is one of them.
  if (n.type === 'database' && picked.value.size > 1 && picked.value.has(n.id)) {
    const names = pickedDatabases().map((x) => x.database ?? x.label);
    menu.value = {
      x: e.clientX, y: e.clientY,
      items: [
        { label: t('explorer:menu.selectedDatabases', { n: names.length }), header: true },
        { label: t('explorer:menu.copyNames'), action: () => copy(names.join('\n')) },
        { label: t('explorer:menu.copyNamesComma'), action: () => copy(names.join(', ')) },
        { label: t('explorer:menu.clearSelection'), divided: true, action: () => { picked.value = new Set(); } },
      ],
    };
    return;
  }
  const items: MenuItem[] = [];
  const cid = n.connectionId;
  const db = n.database ?? '';
  switch (n.type) {
    case 'entprofile': {
      const e = n.ent!;
      const pending = e.profile!.pending_request;
      if (pending) items.push({ label: t('enterprise:menu.withdraw'), action: () => withdrawRequest(pending.id) });
      else items.push({ label: t('enterprise:menu.request'), action: () => ent.openRequest(e.connection, e.profile!) });
      break;
    }
    case 'entgroup':
      items.push({ label: t('enterprise:sync'), action: () => void ent.sync().catch((err) => ElMessage.error(String(err?.message ?? err))) });
      break;
    case 'connection': {
      const c = conns.byId(cid!)!;
      const connected = conns.isConnected(cid!);
      const d = conns.driverOf(cid!);
      if (connected) {
        if (d && !d.databases_label) {
          const first = conns.live[cid!]?.databases[0] ?? '';
          items.push({ label: t('explorer:menu.newQuery'), action: () => newQuery(cid!, first) });
          items.push({ label: t('menu:file.newNotebook'), action: () => tabs.newNotebook({ connectionId: cid!, database: first }) });
        }
        items.push({ label: t('common:refresh'), action: () => retryConnect(cid!) });
        items.push({ label: t('common:disconnect'), action: () => disconnect(cid!) });
      } else {
        items.push({ label: t('common:connect'), action: () => retryConnect(cid!) });
        // Failed or still connecting: let go of whatever it holds.
        if (conns.live[cid!]) items.push({ label: t('common:disconnect'), action: () => disconnect(cid!) });
      }
      if (d?.capabilities.monitor) items.push({ label: t('explorer:menu.monitor'), action: () => tabs.openMonitor(cid!) });
      if (d?.capabilities.server_settings) items.push({ label: t('configCompare:menu'), action: () => tabs.openConfigCompare(cid!, '') });
      if (d?.capabilities.jobs) items.push({ label: t('explorer:menu.serverJobs'), action: () => useServerJobsStore().reveal(cid!) });
      // Backups of the whole server (Redis, a snapshot of every index…).
      if (connected && d?.backup?.server_wide && d.databases_label) items.push({ label: t('backups:menu'), action: () => tabs.openBackups(cid!, '') });
      if (connected && d?.capabilities.create_database && !c.config.read_only) items.push(guarded(cid!, '', 'create_database', { label: t('explorer:menu.newDatabase'), action: () => createDatabase(cid!) }));
      // Engines without databases (SQLite, KDB+…): the connection is the
      // database, so its actions are here, as on a database node.
      if (d && !d.databases_label && connected) {
        const only = conns.live[cid!]?.databases[0] ?? '';
        items.push({ label: t('search:menu'), action: () => tabs.openSearch(cid!, only) });
        items.push({ label: t('health:menu'), action: () => tabs.openHealth(cid!, only) });
        dbItems(cid!, only, items);
        if (d.capabilities.database_properties) {
          items.push({ label: t('dbProperties:menu'), action: () => { dbProperties.value = { connectionId: cid!, database: only }; } });
        }
      }
      // The company's: no server to copy, nothing to edit or move.
      if (c.managed) {
        const e = ent.of(c);
        if (e?.profile.access?.until && !e.profile.pending_request) {
          items.push({ label: t('enterprise:menu.extend'), divided: true, action: () => ent.openExtension(e.profile.id) });
        }
        if (e?.connection.schedule && !e.profile.pending_request) {
          items.push({ label: t('enterprise:menu.requestOutsideHours'), divided: !e.profile.access?.until, action: () => ent.openRequest(e.connection, e.profile, true) });
        }
        items.push({ label: t('explorer:menu.copyConnectionName'), divided: !e?.profile.access?.until, action: () => copy(c.name) });
        // Its formatter profile: a client-side choice, so here instead of the (company's) form.
        if (d && profilesApply(d.language, d.dialect)) {
          const chosen = connectionProfileId(cid!);
          const active = profileFor(null);
          const choice = (label: string, id: string): MenuItem => ({ label, checked: chosen === id, action: () => { void setConnectionProfile(cid!, id || null); } });
          items.push({
            label: t('format:connection.menu'),
            children: [
              choice(t('format:connection.useActive', { name: active.id === DEFAULT_PROFILE_ID ? t('format:defaultName') : active.name }), ''),
              choice(t('format:defaultName'), DEFAULT_PROFILE_ID),
              ...storedProfiles().map((p) => choice(p.name, p.id)),
            ],
          });
        }
        break;
      }
      items.push({ label: t('explorer:menu.copyServer'), divided: true, action: () => copy(serverText(c)) });
      items.push({ label: t('explorer:menu.copyConnectionName'), action: () => copy(c.name) });
      if (!c.temporary) items.push({ label: t('connString:menu'), action: () => openConnString(cid!) });
      // A file opened from the OS: kept only if saved.
      if (c.temporary) {
        items.push({ label: t('explorer:menu.saveConnection'), divided: true, action: () => saveOpenedFile(c) });
        items.push({ label: t('explorer:menu.closeFile'), action: () => closeOpenedFile(c) });
        break;
      }
      items.push({ label: t('explorer:menu.editConnection'), action: () => ui.editConnection(cid!), divided: true });
      items.push({ label: t('explorer:menu.duplicateConnection'), action: () => ui.duplicateConnection(cid!) });
      items.push({ label: t('explorer:menu.moveTo'), action: () => ui.moveItem({ kind: 'connection', id: cid! }) });
      items.push({ label: t('explorer:menu.deleteConnection'), danger: true, divided: true, action: () => removeConnection(c) });
      break;
    }
    case 'group': {
      const f = n.folder!;
      if (f.id === SAMPLES_FOLDER_ID) items.push({ label: t('samples:menu.openTour'), action: openSampleTour });
      items.push({ label: t('explorer:menu.newConnectionHere'), divided: f.id === SAMPLES_FOLDER_ID, action: () => ui.newConnection(f.id) });
      items.push({ label: t('explorer:menu.newSubfolder'), action: () => ui.newFolder(f.id) });
      items.push({ label: t('explorer:menu.editFolder'), action: () => ui.editFolder(f.id), divided: true });
      items.push({ label: t('explorer:menu.moveTo'), action: () => ui.moveItem({ kind: 'folder', id: f.id }) });
      items.push({ label: t('explorer:menu.disconnectAll'), action: () => disconnectAll(f.id) });
      if (f.id === SAMPLES_FOLDER_ID) items.push({ label: t('samples:menu.remove'), danger: true, divided: true, action: removeSamples });
      items.push({ label: t('explorer:menu.deleteFolder'), danger: true, divided: f.id !== SAMPLES_FOLDER_ID, action: () => removeFolder(f) });
      break;
    }
    case 'database':
      items.push({ label: t('explorer:menu.newQuery'), action: () => newQuery(cid!, db) });
      items.push({ label: t('menu:file.newNotebook'), action: () => tabs.newNotebook({ connectionId: cid!, database: db }) });
      items.push({ label: t('search:menu'), action: () => tabs.openSearch(cid!, db) });
      items.push({ label: t('health:menu'), action: () => tabs.openHealth(cid!, db) });
      dbItems(cid!, db, items);
      items.push({ label: t('common:refresh'), divided: true, action: () => loadDatabase(cid!, db, true) });
      items.push({ label: t('explorer:menu.copyName'), action: () => copy(db) });
      {
        // Engines whose database is the schema rename it here.
        const renameDb = databaseRenameItem(cid!, db, openRename);
        if (renameDb) items.push(renameDb);
      }
      if (conns.driverOf(cid!)?.capabilities.database_properties) {
        items.push({ label: t('dbProperties:menu'), divided: true, action: () => { dbProperties.value = { connectionId: cid!, database: db }; } });
      }
      if (conns.driverOf(cid!)?.capabilities.drop_database && !conns.byId(cid!)?.config.read_only) {
        items.push(guarded(cid!, db, 'drop_database', { label: t('explorer:menu.dropDatabase'), danger: true, divided: true, action: () => dropDatabase(cid!, db) }));
      }
      break;
    case 'queries':
      items.push({ label: t('explorer:menu.newQuery'), action: () => newQuery(cid!, db) });
      items.push({ label: t('common:refresh'), action: () => conns.loadQueries(cid!, db, true) });
      break;
    case 'query':
      items.push({ label: t('common:open'), action: () => open(n, false) });
      items.push({ label: t('explorer:menu.renameEllipsis'), action: () => renameQuery(n.query!) });
      items.push({ label: t('common:duplicate'), action: () => duplicateQuery(n.query!) });
      items.push({ label: t('common:delete'), danger: true, divided: true, action: () => deleteQuery(n.query!) });
      break;
    case 'projects':
      items.push({ label: t('explorer:menu.linkProject'), action: () => linkProject(cid!, db, 'link') });
      items.push({ label: t('explorer:menu.cloneProject'), action: () => linkProject(cid!, db, 'clone') });
      items.push({ label: t('common:refresh'), divided: true, action: () => projects.load(true) });
      break;
    case 'project':
      items.push({ label: t('explorer:menu.openInProjects'), action: () => projects.focusProject(n.project!.id) });
      items.push({ label: t('explorer:menu.useThisDatabase'), action: () => projects.useDatabase(n.project!.id, cid!, db) });
      break;
    case 'management': {
      const job = serverJobs.kind(cid!, 'job');
      if (serverJobs.hasScheduler(cid!) && canCreate(cid!, job)) items.push({ label: t('scheduled:server.newJob'), action: () => tabs.openSchedulerObject(cid!, 'job', null) });
      if (serverJobs.scheduler[cid!]?.info?.logs) items.push({ label: t('scheduled:server.log'), action: () => tabs.openSchedulerLog(cid!) });
      items.push({ label: t('common:refresh'), divided: items.length > 0, action: () => void serverJobs.load(cid!) });
      break;
    }
    case 'srvkind':
      items.push(...schedulerKindMenu(cid!, n.schedKind!));
      break;
    case 'srvjob':
      items.push(...serverJobMenu(cid!, n.job!));
      break;
    case 'srvitem':
      items.push(...schedulerItemMenu(cid!, n.schedKind!, n.schedItem!));
      break;
    case 'contexts':
      items.push({ label: t('ai:contexts.new'), action: () => newContext(cid!, db) });
      items.push({ label: t('common:refresh'), action: () => conns.loadContexts(cid!, true) });
      break;
    case 'context':
      items.push({ label: t('common:open'), action: () => open(n, false) });
      items.push({ label: t('explorer:menu.renameEllipsis'), action: () => renameContext(n.context!) });
      items.push({ label: t(n.context!.active ? 'ai:contexts.deactivate' : 'ai:contexts.activate'), action: () => toggleContext(n.context!) });
      items.push({ label: t('common:delete'), danger: true, divided: true, action: () => deleteContext(n.context!) });
      break;
    case 'migrations':
      items.push({ label: t('explorer:menu.newMigration'), action: () => newMigration(cid!, db) });
      items.push({ label: t('common:refresh'), action: () => conns.loadMigrations(cid!, db, true) });
      break;
    case 'diagrams':
      items.push({ label: t('explorer:menu.newDiagram'), action: () => newDiagram(cid!, db) });
      items.push({ label: t('common:refresh'), action: () => conns.loadDiagrams(cid!, db, true) });
      break;
    case 'diagram':
      items.push({ label: t('common:open'), action: () => openSavedDiagram(n.diagram!) });
      items.push({ label: t('explorer:menu.renameEllipsis'), action: () => renameSavedDiagram(n.diagram!) });
      items.push({ label: t('common:duplicate'), action: () => duplicateSavedDiagram(n.diagram!) });
      items.push({ label: t('diagram:saved.delete'), danger: true, divided: true, action: () => deleteSavedDiagram(n.diagram!) });
      break;
    case 'migration':
      items.push({ label: t('common:open'), action: () => openSavedMigration(n.migration!) });
      items.push({ label: t('explorer:menu.renameEllipsis'), action: () => renameSavedMigration(n.migration!) });
      items.push({ label: t('common:duplicate'), action: () => duplicateSavedMigration(n.migration!) });
      items.push({ label: t('migration:saved.delete'), danger: true, divided: true, action: () => deleteSavedMigration(n.migration!) });
      break;
    case 'folder': {
      // Inside a schema node, new objects go to that schema.
      const d = conns.driverOf(cid!);
      if (d?.designer && d.designer.kind === n.kindId) {
        items.push({ label: `${tb(d.designer.label)}…`, action: () => tabs.openDesigner(cid!, db, n.schema ?? null) });
      }
      for (const tpl of d?.create_templates.filter((x) => x.kind === n.kindId) ?? []) {
        items.push({ label: tb(tpl.label), action: () => newFromTemplate(cid!, db, tpl, n.schema ?? defaultSchema(cid!)) });
      }
      if (d?.supports_dependencies && n.kindId && n.spec?.kind) {
        items.push({ label: t('dependencies:lineageMenu'), divided: items.length > 0, action: () => tabs.openDatabaseLineage(cid!, db, { schemas: n.schema ? [n.schema] : [], kinds: [n.kindId!] }) });
      }
      items.push({ label: t('common:refresh'), divided: items.length > 0, action: () => (n.spec ? conns.loadFolder(cid!, db, n.spec, true) : conns.refreshDatabase(cid!, db)) });
      break;
    }
    case 'schema': {
      const s = n.schema!;
      const d = conns.driverOf(cid!);
      items.push({ label: t('explorer:menu.newQuery'), action: () => newQuery(cid!, db) });
      items.push({ label: t('menu:file.newNotebook'), action: () => tabs.newNotebook({ connectionId: cid!, database: db }) });
      if (d?.designer) items.push({ label: `${tb(d.designer.label)}…`, action: () => tabs.openDesigner(cid!, db, s) });
      for (const tpl of d?.create_templates ?? []) items.push({ label: tb(tpl.label), action: () => newFromTemplate(cid!, db, tpl, s) });
      if (d?.supports_dependencies) items.push({ label: t('dependencies:lineageMenu'), action: () => tabs.openDatabaseLineage(cid!, db, { schemas: [s] }) });
      items.push({ label: t('common:refresh'), divided: true, action: () => loadDatabase(cid!, db, true) });
      items.push({ label: t('explorer:menu.copyName'), action: () => copy(s) });
      const renameSchema = schemasEditable(cid!) && renameItem({ connectionId: cid!, database: db, target: { what: 'schema', database: db || null, schema: s } }, openRename, true);
      if (renameSchema) items.push(renameSchema);
      if (schemasEditable(cid!)) {
        items.push({ label: t('schemas:menuDrop'), danger: true, divided: !renameSchema, action: () => { schemaDialog.value = { connectionId: cid!, database: db, mode: 'drop', schema: s }; } });
      }
      break;
    }
    case 'object': {
      const o = n.object!;
      const ref = { kind: o.kind, schema: o.schema, name: o.name };
      const kind = conns.driverOf(cid!)?.object_kinds.find((k) => k.id === o.kind);
      if (kind?.browsable ?? true) items.push({ label: t('explorer:menu.viewData'), action: () => tabs.openObject(cid!, db, ref, 'data', false) });
      if (kind?.has_columns ?? true) items.push({ label: t('explorer:menu.structure'), action: () => tabs.openObject(cid!, db, ref, 'structure', false) });
      // "Modificar…": the designer on this table, where the engine designs this kind and applies ALTERs.
      const dz = conns.driverOf(cid!);
      if (dz?.designer && dz.supports_schema_sync && dz.designer.kind === o.kind && !conns.byId(cid!)?.config.read_only) {
        items.push({ label: t('designer:alter.menu'), action: () => tabs.openDesigner(cid!, db, o.schema ?? null, ref) });
      }
      if (kind?.has_definition ?? true) items.push({ label: t('explorer:menu.definition'), action: () => tabs.openObject(cid!, db, ref, 'definition', false) });
      if (kind?.browsable ?? true) items.push({ label: t('dataCompare:menu'), action: () => tabs.openDataCompare(cid!, db, ref) });
      if (cloneable(conns.driverOf(cid!), kind, o.kind)) items.push({ label: t('cloneTable:menu'), action: () => { cloning.value = { connectionId: cid!, database: db, object: ref }; } });
      if ((kind?.browsable ?? true) && (kind?.has_columns ?? true) && !conns.byId(cid!)?.config.read_only) {
        items.push({ label: t('dataGen:menu'), action: () => { generatingData.value = { connectionId: cid!, database: db, table: ref }; } });
      }
      // Only reads here: the copy goes to another database.
      if ((kind?.browsable ?? true) && (kind?.has_columns ?? true)) items.push({ label: t('subset:menu'), action: () => tabs.openSubset(cid!, db, ref) });
      // Only where the engine searches vectors; the dialog says when the table has no vector column.
      if ((kind?.browsable ?? true) && conns.driverOf(cid!)?.vector_search) {
        items.push({ label: t('vectors:search.menu'), action: () => { vectorSearching.value = { connectionId: cid!, database: db, object: ref }; } });
        items.push({ label: t('vectors:map.menu'), action: () => { vectorMapping.value = { connectionId: cid!, database: db, object: ref }; } });
      }
      if (kind?.browsable ?? true) {
        items.push({
          label: t('explorer:menu.newSelectQuery'), divided: true,
          action: async () => {
            const { api } = await import('../api/client');
            newQuery(cid!, db, await api.browseQuery(cid!, db, ref, 100), o.name);
          },
        });
      }
      const lang = conns.driverOf(cid!)?.language;
      if ((kind?.browsable ?? true) && (kind?.has_columns ?? true) && (lang === 'sql' || lang === 'cql')) {
        items.push({ label: t('queryBuilder:menu'), action: () => tabs.openQueryBuilder(cid!, db, ref) });
      }
      items.push({ label: t('explorer:menu.copyName'), divided: true, action: () => copy(o.schema ? `${o.schema}.${o.name}` : o.name) });
      if (indexesShown(cid!, o)) items.splice(kind?.has_columns ?? true ? 2 : 1, 0, { label: t('explorer:indexes.menu'), action: () => tabs.openIndexes(cid!, db, ref) });
      if (conns.driverOf(cid!)?.supports_dependencies) {
        items.splice(
          items.findIndex((i) => i.label === t('explorer:menu.copyName')), 0,
          { label: t('dependencies:menu'), action: () => tabs.openDependencies(cid!, db, ref) },
          { label: t('dependencies:lineageMenu'), action: () => tabs.openDependencies(cid!, db, ref, null, 'lineage') },
        );
      }
      if (kind?.has_columns) {
        items.push({
          label: t('explorer:menu.refreshColumns'),
          action: () => {
            conns.loadColumns(cid!, db, o, true, { tree: true });
            if (indexesShown(cid!, o)) loadIndexUsage(cid!, db, ref, true, true);
          },
        });
      }
      const rename = renameItem({ connectionId: cid!, database: db, target: { what: 'object', object: ref, parent: o.parent ?? null } }, openRename, true);
      if (rename) items.push(rename);
      items.push({ label: t('explorer:menu.deleteEllipsis'), danger: true, divided: !rename, action: () => dropObjects(cid!, db, [ref]) });
      break;
    }
    case 'column':
      if (n.object && conns.driverOf(cid!)?.supports_dependencies) {
        const o = n.object;
        items.push({ label: t('dependencies:menu'), action: () => tabs.openDependencies(cid!, db, { kind: o.kind, schema: o.schema, name: o.name }, n.label) });
      }
      items.push({ label: t('explorer:menu.copyName'), action: () => copy(n.label) });
      if (n.object) {
        const o = n.object;
        const rename = renameItem({ connectionId: cid!, database: db, target: { what: 'column', table: { kind: o.kind, schema: o.schema, name: o.name }, column: n.label } }, openRename, true);
        if (rename) items.push(rename);
      }
      break;
    case 'indexes':
    case 'index': {
      const o = n.object!;
      const ref = { kind: o.kind, schema: o.schema, name: o.name };
      items.push({ label: t('explorer:indexes.menu'), action: () => tabs.openIndexes(cid!, db, ref, n.type === 'index' ? n.label : null) });
      if (n.type === 'index') items.push({ label: t('explorer:menu.copyName'), action: () => copy(n.label) });
      items.push({ label: t('common:refresh'), divided: true, action: () => loadIndexUsage(cid!, db, ref, true) });
      const target = { connectionId: cid!, database: db, table: ref, index: n.label };
      const rename = n.type === 'index' && renameItem({ connectionId: cid!, database: db, target: { what: 'index', table: ref, index: n.label } }, openRename, true);
      if (rename) items.push(rename);
      const toggle = n.type === 'index' && toggleIndexItem(target, (x) => { droppingIndex.value = x; });
      if (toggle) items.push({ ...toggle, divided: !rename });
      const drop = n.type === 'index' && dropIndexItem(target, (x) => { droppingIndex.value = x; }, !toggle && !rename);
      if (drop) items.push(drop);
      break;
    }
    case 'keyns': {
      const ks = conns.driverOf(cid!)?.key_search;
      const shown = ks?.syntax === 'glob' ? `${n.prefix}*` : n.prefix;
      items.push({ label: t('explorer:menu.searchOnServer', { pattern: shown }), action: () => searchIn(n) });
      items.push({ label: t('explorer:menu.copyPrefix'), action: () => copy(n.prefix ?? '') });
      break;
    }
    default:
      return;
  }
  menu.value = { x: e.clientX, y: e.clientY, items };
}

// -- drag and drop ------------------------------------------------------------------------
// Connections and folders drag onto a row: its top quarter inserts before it,
// the bottom quarter after it, the middle of a folder goes into it (a
// connection's row only splits in before / after). The header / empty area
// means the end of the top level. Folders stay before connections at every
// level (explorerDrop.ts).
const dropTarget = ref<{ id: string; zone: DropZone } | 'root' | null>(null);
let dragged: DragItem | null = null;

function onDragStart(e: DragEvent, n: TNode) {
  dragged = n.type === 'group' ? { kind: 'folder', id: n.folder!.id } : { kind: 'connection', id: n.connectionId! };
  e.dataTransfer?.setData('text/plain', n.label);
  if (e.dataTransfer) e.dataTransfer.effectAllowed = 'move';
}
/** What a drop on this row is about; `undefined` = not a drop target (it falls to the top level). */
function dropOnOf(n: TNode): DropOn | undefined {
  if (n.type === 'group') return { kind: 'folder', id: n.folder!.id };
  if (n.type === 'connection') return { kind: 'connection', id: n.connectionId! };
  return undefined;
}
function zoneOf(e: DragEvent, on: DropOn): DropZone {
  const box = (e.currentTarget as HTMLElement).getBoundingClientRect();
  return dropZone(e.clientY - box.top, box.height, on !== 'root' && on.kind === 'folder');
}
function planFor(on: DropOn, zone: DropZone) {
  return dragged ? planDrop(conns.folders, conns.list, dragged, on, zone) : null;
}
function onRowDragOver(e: DragEvent, n: TNode) {
  const on = dropOnOf(n);
  if (!on || !dragged) return;
  e.stopPropagation();
  const zone = zoneOf(e, on);
  // Nothing would change, or a folder over its own subtree: no drop here.
  if (!planFor(on, zone)) { dropTarget.value = null; return; }
  e.preventDefault();
  if (e.dataTransfer) e.dataTransfer.dropEffect = 'move';
  dropTarget.value = { id: n.id, zone };
}
function onRowDrop(e: DragEvent, n: TNode) {
  const on = dropOnOf(n);
  if (!on || !dragged) return;
  e.stopPropagation();
  void applyDrop(e, on, zoneOf(e, on));
}
function onRootDragOver(e: DragEvent) {
  if (!dragged) return;
  e.preventDefault();
  dropTarget.value = 'root';
}
function onRootDrop(e: DragEvent) {
  if (dragged) void applyDrop(e, 'root', 'into');
}
async function applyDrop(e: DragEvent, on: DropOn, zone: DropZone) {
  e.preventDefault();
  const plan = planFor(on, zone);
  onDragEnd();
  if (!plan) return;
  try {
    await conns.reorderExplorer(plan.kind, plan.parentId, plan.ids);
    const g = plan.parentId && `g:${plan.parentId}`;
    if (g && !expanded.value.includes(g)) expanded.value = [...expanded.value, g];
  } catch (err) {
    ElMessage.error(String((err as { message?: string })?.message ?? err));
  }
}
function isDropOn(n: TNode, zone: DropZone): boolean {
  const d = dropTarget.value;
  return typeof d === 'object' && d !== null && d.id === n.id && d.zone === zone;
}
function onDragEnd() {
  dragged = null;
  dropTarget.value = null;
}

// -- sizing / filter ------------------------------------------------------------------------
const wrap = ref<HTMLDivElement | null>(null);
const height = ref(400);
let ro: ResizeObserver | null = null;
onMounted(() => {
  ro = new ResizeObserver(() => { height.value = wrap.value?.clientHeight ?? 400; });
  if (wrap.value) ro.observe(wrap.value);
});
onBeforeUnmount(() => ro?.disconnect());

// -- full name of a cut-off node, after resting the pointer on it ----------------------
// One floating tooltip for the whole (virtualized) tree instead of one per node.
const tip = ref<{ text: string; x: number; y: number } | null>(null);
let tipTimer: ReturnType<typeof setTimeout> | undefined;
function hideTip() {
  clearTimeout(tipTimer);
  tip.value = null;
}
function onTreeOver(e: MouseEvent) {
  const label = (e.target as HTMLElement).closest<HTMLElement>('.ex-label');
  if (!label) return hideTip();
  clearTimeout(tipTimer);
  tipTimer = setTimeout(() => {
    // Only when the name doesn't fit.
    if (!label.isConnected || label.scrollWidth <= label.clientWidth) return;
    const r = label.getBoundingClientRect();
    tip.value = { text: label.textContent ?? '', x: r.left, y: r.bottom + 4 };
  }, 700);
}
onBeforeUnmount(() => clearTimeout(tipTimer));

// eslint-disable-next-line @typescript-eslint/no-explicit-any -- also calls the tree's internal expand/collapse methods, outside its typed API
const tree = ref<any>(null);
const filter = ref('');
// el-tree-v2's filter opens every node it keeps (all of them for an empty
// query) and never says so: after filtering, the tree's expansion is set
// here instead, so no connection or database opens by itself.
function applyFilter() {
  const q = filter.value.trim();
  tree.value?.filter(q);
  // Cleared: back to what was open (`expanded` only changes by hand).
  // Filtering: open the way to each match, not the matches themselves.
  tree.value?.setExpandedKeys(q ? pathsTo(q) : expanded.value);
}
function pathsTo(q: string): string[] {
  const keys: string[] = [];
  const walk = (n: TNode): boolean => {
    let below = false;
    for (const c of n.children ?? []) if (walk(c)) below = true;
    if (below) keys.push(n.id);
    return below || filterNode(q, n);
  };
  data.value.forEach(walk);
  return keys;
}
/** Text matches names and connection tags; `tag:prod` only tags. */
function filterNode(q: string, n: TNode) {
  const text = q.trim().toLowerCase();
  if (!text) return true;
  const tags = n.type === 'connection' ? tagsOf(n.connectionId).map((t) => t.toLowerCase()) : [];
  if (text.startsWith('tag:')) {
    const want = text.slice(4).trim();
    return n.type === 'connection' && tags.some((t) => (want ? t === want : true));
  }
  // Rows that aren't objects ("Cargando…", "Cargar más") never match.
  if (n.type === 'status' || n.type === 'objmore' || n.type === 'srvnote' || n.type === 'srvsystem') return false;
  // "En el código" found the text in its definition.
  if (n.codeLine) return true;
  const label = n.qualifier ? `${n.qualifier}.${n.label}` : n.label;
  return label.toLowerCase().includes(text) || tags.some((t) => t.includes(text));
}
const tagsOf = (connectionId?: string) => (connectionId ? conns.byId(connectionId)?.tags ?? [] : []);
/** How a connection reaches its server (SSH tunnel, AWS SSM, Kubernetes): its chip. */
const WAY_LABEL = { ssh: 'SSH', ssm: 'SSM', k8s: 'K8s' } as const;
function wayOf(id: string | undefined): 'ssh' | 'ssm' | 'k8s' | null {
  return id ? networkWay(conns.byId(id)?.config.options) : null;
}
/** Clicking a tag shows only its connections; clicking it again, all. */
function filterByTag(tag: string) {
  filter.value = activeTag.value?.toLowerCase() === tag.toLowerCase() ? '' : `tag:${tag}`;
  onFilterInput();
}

// -- the filter beyond the loaded folders ----------------------------------------------------
// The tree reads folder by folder, so typing also looks for the text, after
// a pause, in the databases in sight: open ones (or each connected one's
// default, when none is open). First in the explorer cache (at once, also
// while connecting), then on the server by name (a narrow query); with "En
// el código", also in the objects' definitions ("Buscar en la base"'s code
// search). What it finds shows in its kind folder, as if loaded, and the
// filter opens the way to it. Engines whose metadata reads are billed
// (BigQuery) ask the server on Enter only.

/** What the filter found in a database for `pattern`. */
interface FilterFinds {
  pattern: string;
  /** By name: the cache's, then the server's. */
  names: DbObject[];
  /** The server answered for the names. */
  server: boolean;
  /** "En el código": the objects whose definition holds it, and each one's first line. */
  code: DbObject[];
  lines: Map<string, { line: number; text: string }>;
  /** Objects whose code couldn't be read (no permission). */
  unreadable: number;
  searching: boolean;
  codeSearching: boolean;
}
const finds = reactive<Record<string, FilterFinds>>({});
/** The filter's text once typing pauses: what `finds` answer. */
const needle = ref('');
/** "En el código": the filter also looks in definitions. */
const inCode = ref(readJson<boolean>('dbine.explorerFilterCode', false));
watch(inCode, (v) => {
  writeJson('dbine.explorerFilterCode', v);
  scheduleFinds(false);
});
/** Fewest letters the code search waits for (each one reads definitions). */
const CODE_MIN = 3;

/** What the filter found for folder `spec` of a database, not among `have`. */
function filterFound(cid: string, db: string, spec: FolderSpec, have: DbObject[]): DbObject[] {
  const f = finds[dbKey(cid, db)];
  if (!needle.value || !f || f.pattern !== needle.value) return [];
  return foundFor(f.code.length ? [...f.names, ...f.code] : f.names, spec, have);
}
/** The code search's first matching line in `o`, as the row's tooltip. */
function codeLineOf(cid: string, db: string, o: DbObject): string | undefined {
  const f = finds[dbKey(cid, db)];
  if (!needle.value || !f || f.pattern !== needle.value || !f.lines.size) return undefined;
  const hit = f.lines.get(objectId(o));
  return hit ? t('explorer:filter.codeLine', { line: hit.line, text: hit.text }) : undefined;
}

/** The databases the filter looks in: the open ones (also not connected
 *  yet: the cache answers), or each connected connection's default one. */
function filterScope(): [string, string][] {
  const dbs = new Map<string, [string, string]>();
  for (const key of expanded.value) {
    const n = findNode(key);
    if (!n?.connectionId || conns.driverOf(n.connectionId)?.key_search) continue;
    if (n.type === 'database') dbs.set(dbKey(n.connectionId, n.database ?? ''), [n.connectionId, n.database ?? '']);
    else if (n.type === 'connection' && !conns.driverOf(n.connectionId)?.databases_label) {
      const only = conns.live[n.connectionId]?.databases[0];
      if (only !== undefined) dbs.set(dbKey(n.connectionId, only), [n.connectionId, only]);
    }
  }
  if (!dbs.size) {
    for (const c of localList.value) {
      const live = conns.live[c.id];
      if (live?.status !== 'connected' || conns.driverOf(c.id)?.key_search) continue;
      const db = live.defaultDatabase || live.databases[0] || '';
      dbs.set(dbKey(c.id, db), [c.id, db]);
    }
  }
  return [...dbs.values()];
}
/** A database's finds for `q`: the current ones, or new ones. */
function findsFor(cid: string, db: string, q: string): FilterFinds {
  const k = dbKey(cid, db);
  const cur = finds[k];
  if (cur?.pattern === q) return cur;
  finds[k] = { pattern: q, names: [], server: false, code: [], lines: new Map(), unreadable: 0, searching: false, codeSearching: false };
  return finds[k];
}
const isBilled = (cid: string) => !!conns.driverOf(cid)?.capabilities.billed_metadata;

let nameTimer: ReturnType<typeof setTimeout> | undefined;
let codeTimer: ReturnType<typeof setTimeout> | undefined;
/** Typing (or clearing): the loaded tree at once, the rest after a pause. */
function onFilterInput() {
  applyFilter();
  scheduleFinds(false);
}
/** `now` (Enter): without the pause, and the billed engines too. */
function scheduleFinds(now: boolean) {
  clearTimeout(nameTimer);
  clearTimeout(codeTimer);
  const q = filter.value.trim();
  if (!q || activeTag.value !== null) {
    needle.value = '';
    stopCode();
    for (const k of Object.keys(finds)) delete finds[k];
    return;
  }
  nameTimer = setTimeout(() => {
    needle.value = q;
    void searchNames(q, now);
  }, now ? 0 : 300);
  if (inCode.value && q.length >= CODE_MIN) {
    codeTimer = setTimeout(() => void searchCode(q, now), now ? 0 : 700);
  } else {
    stopCode();
    for (const f of Object.values(finds)) {
      f.code = [];
      f.lines = new Map();
      f.unreadable = 0;
    }
  }
}
onBeforeUnmount(() => {
  clearTimeout(nameTimer);
  clearTimeout(codeTimer);
  stopCode();
});

/** Names: the cache's at once, then the server's (it wins: the cache may
 *  hold something dropped since). A server that can't answer leaves the
 *  cache's. */
async function searchNames(q: string, now: boolean) {
  const dbs = filterScope();
  const inScope = new Set(dbs.map(([c, d]) => dbKey(c, d)));
  for (const k of Object.keys(finds)) if (!inScope.has(k)) delete finds[k];
  await Promise.all(dbs.map(async ([cid, db]) => {
    const k = dbKey(cid, db);
    const f = findsFor(cid, db, q);
    if (f.server && !now) return;
    f.searching = true;
    try {
      const cached = await conns.searchCached(cid, db, q);
      if (finds[k] !== f) return;
      if (!f.server) f.names = cached;
      if (!conns.isConnected(cid) || (isBilled(cid) && !now)) return;
      const server = await conns.searchObjectsOrNull(cid, db, q, { tree: true, limit: 200 });
      if (finds[k] !== f || !server) return;
      f.names = server;
      f.server = true;
    } finally {
      if (finds[k] === f) f.searching = false;
    }
  }));
}

/** Code searches in flight (`search_database` ids), stopped by the next one. */
let codeRuns: string[] = [];
function stopCode() {
  for (const id of codeRuns) invoke('cancel_query', { args: { session_id: `search:${id}` } }).catch(() => {});
  codeRuns = [];
}
/** "En el código": each connected database's definitions, on a session of
 *  its own (the tree's stays free); billed engines' on Enter only (`now`). */
async function searchCode(q: string, now: boolean) {
  stopCode();
  const dbs = filterScope().filter(([cid]) => conns.isConnected(cid) && (now || !isBilled(cid)));
  await Promise.all(dbs.map(async ([cid, db]) => {
    const k = dbKey(cid, db);
    const f = findsFor(cid, db, q);
    const id = crypto.randomUUID();
    codeRuns.push(id);
    f.codeSearching = true;
    try {
      const r = await invoke<{ hits: CodeHit[]; unreadable: string[] }>('search_database', {
        args: {
          connection_id: cid, database: db, search_id: id, names: false, code: true,
          query: { text: q, case_sensitive: false, whole_word: false, kinds: [], max_hits: 500 },
        },
      });
      if (finds[k] !== f || !inCode.value) return;
      const { objects, lines } = codeObjects(r.hits);
      f.code = objects;
      f.lines = lines;
      f.unreadable = r.unreadable.length;
    } catch {
      // Stopped by the next search, or the server refused: nothing to add.
    } finally {
      codeRuns = codeRuns.filter((x) => x !== id);
      if (finds[k] === f) f.codeSearching = false;
    }
  }));
}

/** The line under the filter: what it's doing, or what it can't. */
const filterNote = computed(() => {
  const q = filter.value.trim();
  if (!q || activeTag.value !== null) return '';
  const now = Object.values(finds).filter((f) => f.pattern === needle.value);
  if (now.some((f) => f.searching)) return t('explorer:filter.searching');
  if (now.some((f) => f.codeSearching)) return t('explorer:filter.searchingCode');
  const billed = [...new Set(Object.entries(finds)
    .filter(([k, f]) => f.pattern === needle.value && !f.server && isBilled(k.split('\u0000')[0]))
    .map(([k]) => conns.driverOf(k.split('\u0000')[0])?.name ?? ''))].filter(Boolean);
  if (billed.length) return t('explorer:filter.enterBilled', { engines: listOf(billed) });
  if (inCode.value && q.length < CODE_MIN) return t('explorer:filter.codeMin', { n: CODE_MIN });
  const unreadable = now.reduce((n, f) => n + f.unreadable, 0);
  if (inCode.value && unreadable) return t('explorer:filter.codeUnreadable', { count: unreadable, n: unreadable.toLocaleString(locale()) });
  return '';
});

// What's found (and any background re-read) changes the tree's data: the
// filter runs again over it, so new rows are filtered like the rest and the
// way to them opens.
watch(data, () => {
  if (filter.value.trim()) void nextTick(applyFilter);
});
/** The tag the explorer is filtered by (`tag:prod`), if any. */
const activeTag = computed(() => {
  const m = /^tag:\s*(.*)$/i.exec(filter.value.trim());
  return m ? m[1] : null;
});
function clearFilter() {
  filter.value = '';
  onFilterInput();
}

// -- reveal (from a tab: double click / "Ir a la base") -------------------------------------
function findNode(id: string, nodes: TNode[] = data.value): TNode | null {
  for (const n of nodes) {
    if (n.id === id) return n;
    const inner = n.children ? findNode(id, n.children) : null;
    if (inner) return inner;
  }
  return null;
}

watch(() => ui.reveal?.seq, async () => {
  const r = ui.reveal;
  const c = r ? conns.byId(r.connectionId) : null;
  if (!r || !c) return;
  if (filter.value) { filter.value = ''; onFilterInput(); }
  if (!(await ensureConnectedOrTell(c.id))) return;
  const d = conns.driverOf(c.id);
  // No database ("Ir a…" a connection): the connection's own node.
  const connOnly = !!d?.databases_label && !r.database && !r.queryId && !r.object;
  if (!connOnly) await Promise.all([conns.loadLevel(c.id, r.database), conns.loadQueries(c.id, r.database)]);
  // Everything above the target must be open.
  const keys: string[] = [];
  for (let f = conns.folders.find((x) => x.id === c.folder_id), g = 0; f && g < 50; f = conns.folders.find((x) => x.id === f!.parent_id), g++) {
    keys.unshift(`g:${f.id}`);
  }
  keys.push(`c:${c.id}`);
  const dbNode = d?.databases_label && !connOnly ? `d:${c.id}:${r.database}` : `c:${c.id}`;
  if (d?.databases_label && !connOnly) keys.push(dbNode);
  let target = dbNode;
  if (r.queryId) {
    keys.push(`qs:${c.id}:${r.database}`);
    target = `q:${r.queryId}`;
  } else if (r.object) {
    // The schema node (when the tree has that level) and the kind folder.
    const s = r.object.schema;
    const declared = !!d?.key_search || !!d?.object_kinds.some((k) => k.id === r.object!.kind);
    const kind = declared ? r.object.kind : '__other';
    const grouped = s != null && !!schemaLevel(c.id, r.database)?.includes(s);
    if (grouped) {
      keys.push(`s:${c.id}:${r.database}:${s}`, `f:${c.id}:${r.database}:${s}:${kind}`);
    } else {
      keys.push(`f:${c.id}:${r.database}:${kind}`);
    }
    // Its folder's first page, with the object in it even when it's
    // further down a big folder.
    if (d && !d.key_search) {
      const spec: FolderSpec = declared
        ? { schema: grouped ? s : null, kind: r.object.kind }
        : { schema: grouped ? s : null, kind: null, other: d.object_kinds.map((k) => k.id) };
      await conns.loadFolder(c.id, r.database, spec);
      const st = conns.objectFolders[folderKey(c.id, r.database, spec)];
      const o = r.object;
      if (st && !st.items.some((x) => x.kind === o.kind && x.name === o.name && (x.schema ?? null) === (o.schema ?? null))) {
        st.items.push({ kind: o.kind, schema: o.schema ?? null, name: o.name, parent: null });
      }
    }
    // Keys only: another kind (a search index) isn't nested by the separator.
    const sep = revealSeparator(d, r.object.kind);
    if (sep) {
      // The namespace folders down to the key (those that exist are opened).
      const parts = r.object.name.split(sep);
      for (let i = 1; i < parts.length; i++) keys.push(`kn:${c.id}:${r.database}:${parts.slice(0, i).join(sep)}${sep}`);
    }
    target = `o:${c.id}:${r.database}:${r.object.kind}:${r.object.schema ?? ''}:${r.object.name}`;
  }
  expanded.value = [...new Set([...expanded.value, ...keys])];
  await nextTick();
  await nextTick();
  tree.value?.setCurrentKey(target);
  tree.value?.scrollToNode(target, 'center');
  if (!r.menu) return;
  await nextTick();
  const node = findNode(target);
  const el = document.querySelector(`.ex-tree [data-key="${CSS.escape(target)}"]`);
  if (!node || !el) return;
  const rect = el.getBoundingClientRect();
  onContext(new MouseEvent('contextmenu', { clientX: rect.left + 40, clientY: rect.bottom }), node);
});

// -- multiple selection of objects or databases (Cmd/Ctrl+click, Shift+click) ----------
const picked = ref<Set<string>>(new Set());
let anchor: TNode | null = null;
/** Nodes that can be picked together (one type at a time). */
const pickable = (n: TNode | null): n is TNode => !!n && (n.type === 'object' || n.type === 'database');
/** The picked database nodes (of any connection). */
function pickedDatabases(): TNode[] {
  const out: TNode[] = [];
  const walk = (list: TNode[]) => list.forEach((x) => {
    if (x.type === 'database' && picked.value.has(x.id)) out.push(x);
    if (x.children) walk(x.children);
  });
  walk(data.value);
  return out;
}
function findParent(list: TNode[], id: string): TNode[] | null {
  for (const n of list) {
    if (n.children?.some((c) => c.id === id)) return n.children;
    const deeper = n.children ? findParent(n.children, id) : null;
    if (deeper) return deeper;
  }
  return null;
}
/** The picked object nodes (same connection and database as `n`). */
function pickedNodes(n: TNode): TNode[] {
  const out: TNode[] = [];
  const walk = (list: TNode[]) => list.forEach((x) => {
    if (x.type === 'object' && picked.value.has(x.id) && x.connectionId === n.connectionId && x.database === n.database) out.push(x);
    if (x.children) walk(x.children);
  });
  walk(data.value);
  return out;
}

let lastClick = { id: '', at: 0 };
async function withdrawRequest(requestId: string) {
  try {
    await ent.cancelRequest(requestId);
  } catch (err) {
    ElMessage.error(errorMessage(err));
  }
}

function onClick(n: TNode, node: { expanded: boolean; isLeaf?: boolean }, e?: MouseEvent) {
  if (n.type === 'entprofile') {
    if (!n.ent?.profile?.pending_request) ent.openRequest(n.ent!.connection, n.ent!.profile!);
    return;
  }
  if (pickable(n) && e && (e.metaKey || e.ctrlKey)) {
    // A selection holds one type: picking another type starts over.
    const s = anchor && anchor.type !== n.type ? new Set<string>() : new Set(picked.value);
    // The node open so far joins the selection too.
    if (anchor && anchor.type === n.type && !s.size) s.add(anchor.id);
    if (s.has(n.id)) s.delete(n.id);
    else s.add(n.id);
    picked.value = s;
    anchor = n;
    return;
  }
  if (pickable(n) && e?.shiftKey && anchor && anchor.type === n.type) {
    const siblings = findParent(data.value, n.id) ?? [];
    const a = siblings.findIndex((x) => x.id === anchor!.id);
    const b = siblings.findIndex((x) => x.id === n.id);
    if (a >= 0 && b >= 0) {
      const s = new Set(picked.value);
      for (const x of siblings.slice(Math.min(a, b), Math.max(a, b) + 1)) if (x.type === n.type) s.add(x.id);
      picked.value = s;
      return;
    }
  }
  if (n.type === 'objmore' && n.spec) {
    void conns.moreFolder(n.connectionId!, n.database ?? '', n.spec);
    return;
  }
  if (n.type === 'keymore') {
    conns.moreKeys(n.connectionId!, n.database ?? '');
    return;
  }
  if (n.type === 'keysearch' || n.type === 'connerr' || n.type === 'srvnote') return;
  if (n.type === 'srvsystem' && n.connectionId) {
    serverJobs.toggleSystem(n.connectionId);
    return;
  }
  if (n.type === 'project' && n.project && n.connectionId) {
    void projects.useDatabase(n.project.id, n.connectionId, n.database ?? '');
    projects.focusProject(n.project.id);
    return;
  }
  if (n.type === 'index' && n.object && n.connectionId) {
    const o = n.object;
    tabs.openIndexes(n.connectionId, n.database ?? '', { kind: o.kind, schema: o.schema, name: o.name }, n.label);
    return;
  }
  if (picked.value.size) picked.value = new Set();
  anchor = n;
  // Objects and queries open on click (expanding them needs the arrow);
  // everything else toggles.
  if (n.type !== 'object' && n.type !== 'query' && n.type !== 'migration' && n.type !== 'diagram' && n.type !== 'context'
    && n.type !== 'srvjob' && n.type !== 'srvitem' && n.type !== 'srvlog') {
    if (!node.isLeaf) tree.value?.[node.expanded ? 'collapseNode' : 'expandNode'](node);
    return;
  }
  // el-tree-v2 has no dblclick event: tell a double click by timing.
  const now = Date.now();
  const dbl = lastClick.id === n.id && now - lastClick.at < 350;
  lastClick = { id: n.id, at: now };
  open(n, !dbl);
}

/** "Importar conexiones" is open. */
const importing = ref(false);
/** The tool the first-run suggestion found, to open the dialog on it. */
const importSource = ref<'dbeaver' | 'dbgate' | 'datagrip' | 'azure_data_studio' | 'ssms' | null>(null);
</script>

<template>
  <div class="ex">
    <div class="ex-header">
      <span class="nm-section-title" style="margin: 0">{{ $t('explorer:title') }}</span>
      <div class="nm-spacer" />
      <template v-if="!showEnterprise">
        <button :aria-label="$t('explorer:header.newConnection')" class="ide-icon-btn" :title="$t('explorer:header.newConnection')" @click="ui.newConnection()">
          <el-icon><ei-plus /></el-icon>
        </button>
        <button :aria-label="$t('explorer:header.openFile')" class="ide-icon-btn" :title="$t('explorer:header.openFile')" @click="pickAndOpen()">
          <el-icon><ei-folder-opened /></el-icon>
        </button>
        <button :aria-label="$t('explorer:header.newFolder')" class="ide-icon-btn" :title="$t('explorer:header.newFolder')" @click="ui.newFolder(null)">
          <el-icon><ei-folder-add /></el-icon>
        </button>
        <button :aria-label="$t('explorer:header.importConnections')" class="ide-icon-btn" :title="$t('explorer:header.importConnections')" @click="importing = true">
          <el-icon><ei-download /></el-icon>
        </button>
      </template>
      <button
        v-if="ENTERPRISE_ENABLED"
        :aria-label="$t('enterprise:header')" class="ide-icon-btn" :class="{ 'ex-ent-on': ent.signedIn }"
        :title="ent.signedIn ? $t('enterprise:headerSignedIn', { organization: ent.organization }) : $t('enterprise:header')"
        @click="ent.signInOpen = true"
      >
        <el-icon><ei-office-building /></el-icon>
      </button>
      <button :aria-label="$t('explorer:header.reload')" class="ide-icon-btn" :title="$t('explorer:header.reload')" @click="showEnterprise ? ent.sync().catch(() => {}) : conns.load()">
        <el-icon><ei-refresh /></el-icon>
      </button>
    </div>
    <div v-if="ent.signedIn" class="ex-scope" role="tablist">
      <button role="tab" :aria-selected="scope === 'local'" :class="{ on: scope === 'local' }" @click="scope = 'local'">{{ $t('enterprise:tabs.local') }}</button>
      <button role="tab" :aria-selected="scope === 'enterprise'" :class="{ on: scope === 'enterprise' }" @click="scope = 'enterprise'">
        {{ ent.organization }}
        <span v-if="ent.status && !ent.status.online" class="ex-scope-off" :title="$t('enterprise:offline')">●</span>
      </button>
    </div>
    <div class="ex-filter">
      <el-input
        v-model="filter"
        :placeholder="$t('explorer:filter.placeholder')"
        clearable
        size="small"
        @input="onFilterInput"
        @clear="onFilterInput"
        @keydown.esc="clearFilter"
        @keydown.enter="scheduleFinds(true)"
      >
        <template #prefix><el-icon><ei-search /></el-icon></template>
        <template #suffix>
          <button
            class="ex-codebtn"
            :class="{ on: inCode }"
            :aria-pressed="inCode"
            :aria-label="$t('explorer:filter.inCode')"
            :title="$t('explorer:filter.inCode')"
            @click.stop="inCode = !inCode"
          >&lt;/&gt;</button>
        </template>
      </el-input>
      <div v-if="filterNote" class="ex-filter-hint" aria-live="polite">{{ filterNote }}</div>
      <div v-if="activeTag !== null" class="ex-tagbar">
        <span>{{ $t('explorer:filter.onlyTag') }}</span>
        <span v-if="activeTag" class="ex-tag" :style="{ '--t': tagColor(activeTag) }">{{ activeTag }}</span>
        <span v-else>{{ $t('explorer:filter.anyTag') }}</span>
        <button class="ex-tagbar-all" @click="clearFilter">{{ $t('explorer:filter.showAll') }}</button>
      </div>
    </div>
    <div
      ref="wrap"
      class="ex-tree"
      :class="{ 'drop-root': dropTarget === 'root' }"
      @mouseover="onTreeOver"
      @mouseleave="hideTip"
      @mousedown="hideTip"
      @wheel.passive="hideTip"
      @dragover="onRootDragOver"
      @drop="onRootDrop"
    >
      <div v-if="showEnterprise && !ent.connections.length" class="ex-empty">
        <p class="nm-muted">{{ ent.status?.online === false ? $t('enterprise:offline') : $t('enterprise:tree.empty') }}</p>
      </div>
      <div v-else-if="!showEnterprise && conns.loaded && !localList.length && !conns.folders.length" class="ex-empty">
        <p class="nm-muted">{{ $t('explorer:empty.noConnections') }}</p>
        <el-button type="primary" @click="ui.newConnection()">{{ $t('explorer:header.newConnection') }}</el-button>
        <el-button text @click="pickAndOpen()">{{ $t('explorer:empty.openFile') }}</el-button>
      </div>
      <el-tree-v2
        v-else
        ref="tree"
        :data="data"
        :props="{ value: 'id', label: 'label', children: 'children' }"
        :height="height"
        :item-size="22"
        :indent="12"
        :filter-method="filterNode"
        :expand-on-click-node="false"
        :default-expanded-keys="expanded"
        @node-expand="onExpand"
        @node-collapse="onCollapse"
        @node-click="onClick"
        @node-contextmenu="(e: Event, n: TNode) => onContext(e as MouseEvent, n)"
      >
        <template #default="{ data: n }">
          <span
            class="ex-node"
            :class="[n.type, n.status, {
              'drop-here': isDropOn(n, 'into'), 'drop-before': isDropOn(n, 'before'), 'drop-after': isDropOn(n, 'after'),
              picked: picked.has(n.id), off: n.off,
              tinted: n.type === 'connection' && !!conns.colorOf(n.connectionId),
            }]"
            :style="n.type === 'connection' && conns.colorOf(n.connectionId) ? { '--c': conns.colorOf(n.connectionId)! } : undefined"
            :draggable="n.type === 'group' || (n.type === 'connection' && !n.ent)"
            :data-dnd="n.type === 'group' || (n.type === 'connection' && !n.ent) ? '' : undefined"
            @dragstart.stop="onDragStart($event, n)"
            @dragend="onDragEnd"
            @dragover="onRowDragOver($event, n)"
            @drop="onRowDrop($event, n)"
          >
            <template v-if="n.type === 'connection'">
              <span class="ex-conn-ic">
                <EngineIcon :id="conns.byId(n.connectionId)?.config.driver ?? ''" :name="n.hint ?? ''" :size="15" />
                <span class="ex-conn-dot" :class="conns.live[n.connectionId]?.status ?? 'disconnected'" />
              </span>
            </template>
            <span v-else-if="n.type === 'entgroup'" class="ex-conn-ic">
              <EngineIcon :id="n.ent!.connection.driver" :name="n.label" :size="15" />
            </span>
            <el-icon v-else-if="n.type === 'entprofile'" class="ex-ic ent-locked"><ei-lock /></el-icon>
            <el-icon v-else-if="n.type === 'group'" class="ex-ic g" :style="n.color ? { color: n.color } : undefined">
              <ei-folder-opened v-if="expanded.includes(n.id)" /><ei-folder v-else />
            </el-icon>
            <el-icon v-else-if="n.type === 'database'" class="ex-ic"><ei-coin /></el-icon>
            <el-icon v-else-if="n.type === 'schema'" class="ex-ic s"><SchemaIcon /></el-icon>
            <el-icon v-else-if="n.type === 'queries'" class="ex-ic q"><ei-tickets /></el-icon>
            <!-- A kind's group (Tablas, Vistas…) shows its kind's icon; "Otros" a folder. -->
            <el-icon v-else-if="n.type === 'folder' && n.kindId && KIND_ICONS[n.kindId]" class="ex-ic o"><component :is="`ei-${KIND_ICONS[n.kindId]}`" /></el-icon>
            <el-icon v-else-if="n.type === 'folder'" class="ex-ic f"><ei-folder /></el-icon>
            <el-icon v-else-if="n.type === 'query'" class="ex-ic q"><ei-document /></el-icon>
            <el-icon v-else-if="n.type === 'migrations'" class="ex-ic q"><ei-switch /></el-icon>
            <el-icon v-else-if="n.type === 'diagrams' || n.type === 'diagram'" class="ex-ic q"><ei-share /></el-icon>
            <el-icon v-else-if="n.type === 'contexts'" class="ex-ic q"><ei-memo /></el-icon>
            <el-icon v-else-if="n.type === 'management'" class="ex-ic q"><ei-setting /></el-icon>
            <el-icon v-else-if="n.type === 'srvkind'" class="ex-ic f"><ei-folder-opened v-if="expanded.includes(n.id)" /><ei-folder v-else /></el-icon>
            <el-icon v-else-if="n.type === 'srvlog'" class="ex-ic q"><ei-tickets /></el-icon>
            <el-icon v-else-if="n.type === 'srvitem'" class="ex-ic q"><ei-document /></el-icon>
            <el-icon
              v-else-if="n.type === 'srvjob'"
              class="ex-ic mg"
              :class="[n.jobState, { 'is-loading': n.jobState === 'running' }]"
              :title="n.job?.last_outcome ? $t(`scheduled:server.outcome.${n.job.last_outcome}`) : $t('scheduled:neverRan')"
            >
              <ei-loading v-if="n.jobState === 'running'" /><ei-circle-check-filled v-else-if="n.jobState === 'done'" />
              <ei-circle-close-filled v-else-if="n.jobState === 'failed'" /><ei-warning-filled v-else-if="n.jobState === 'interrupted'" />
              <ei-clock v-else />
            </el-icon>
            <el-icon v-else-if="n.type === 'context'" class="ex-ic q"><ei-document /></el-icon>
            <el-icon v-else-if="n.type === 'projects'" class="ex-ic g"><ei-folder-opened /></el-icon>
            <el-icon v-else-if="n.type === 'project'" class="ex-ic g"><ei-folder /></el-icon>
            <el-icon
              v-else-if="n.type === 'migration'"
              class="ex-ic mg"
              :class="[n.state, { 'is-loading': n.state === 'running' }]"
              :title="$t(`migration:saved.state.${n.state}`)"
            >
              <ei-loading v-if="n.state === 'running'" /><ei-circle-check-filled v-else-if="n.state === 'done'" />
              <ei-circle-close-filled v-else-if="n.state === 'failed'" /><ei-warning-filled v-else-if="n.state === 'interrupted'" />
              <ei-remove-filled v-else-if="n.state === 'cancelled'" /><ei-edit-pen v-else />
            </el-icon>
            <el-icon
              v-else-if="n.type === 'column'" class="ex-ic" :class="{ pk: n.pk, fk: n.fk && !n.pk }"
              :title="n.fk ? $t('explorer:indexes.fkTitle', { target: n.fk }) : undefined"
            ><ei-key v-if="n.pk" /><ei-link v-else-if="n.fk" /><ei-minus v-else /></el-icon>
            <el-icon v-else-if="n.type === 'indexes'" class="ex-ic o"><ei-collection /></el-icon>
            <el-icon v-else-if="n.type === 'index'" class="ex-ic ix"><ei-sort /></el-icon>
            <el-icon v-else-if="n.type === 'status' && n.status === 'loading'" class="ex-ic is-loading"><ei-loading /></el-icon>
            <el-icon v-else-if="n.type === 'status' && n.status === 'error'" class="ex-ic err"><ei-warning /></el-icon>
            <el-icon v-else-if="n.type === 'connerr'" class="ex-ic err"><ei-warning /></el-icon>
            <KeySearchRow v-else-if="n.type === 'keysearch'" :connection-id="n.connectionId" :database="n.database ?? ''" />
            <el-icon v-else-if="n.type === 'keyns'" class="ex-ic f"><ei-folder-opened v-if="expanded.includes(n.id)" /><ei-folder v-else /></el-icon>
            <el-icon v-else-if="n.type === 'keymore'" class="ex-ic q"><ei-arrow-down /></el-icon>
            <el-icon v-else-if="n.type === 'objmore'" class="ex-ic q" :class="{ 'is-loading': n.status === 'loading' }"><ei-loading v-if="n.status === 'loading'" /><ei-arrow-down v-else /></el-icon>
            <span v-else-if="n.type === 'object' && n.key?.key_type" class="ex-ktype" :class="n.key.key_type">{{ typeTag(n.key.key_type) }}</span>
            <el-icon v-else-if="n.type === 'object'" class="ex-ic o"><component :is="`ei-${n.icon}`" /></el-icon>
            <span v-if="n.type !== 'keysearch'" class="ex-label" :class="{ keep: n.hintKeep }" :title="n.status === 'error' || n.type === 'srvnote' ? n.label : n.type === 'connerr' ? conns.live[n.connectionId]?.error ?? n.label : undefined"><span v-if="n.qualifier" class="ex-qual">{{ n.qualifier }}.</span>{{ n.label }}</span>
            <span
              v-if="n.type === 'connection' && conns.byId(n.connectionId!)?.temporary"
              class="ex-tag ex-file" :title="$t('explorer:tree.fileTitle', { path: conns.byId(n.connectionId!)?.config.host })"
            >{{ $t('explorer:tree.file') }}</span>
            <span
              v-if="n.type === 'connection' && wayOf(n.connectionId)" class="ex-tag ex-way" :data-way="wayOf(n.connectionId)"
              :title="$t(`tunnel:chip.${wayOf(n.connectionId)}`)"
            >{{ WAY_LABEL[wayOf(n.connectionId)!] }}</span>
            <span v-if="n.type === 'connection' && tagsOf(n.connectionId).length" class="ex-tags">
              <span
                v-for="tag in tagsOf(n.connectionId).slice(0, 2)"
                :key="tag"
                class="ex-tag"
                :style="{ '--t': tagColor(tag) }"
                :title="$t('explorer:filter.tagTitle', { tag })"
                @click.stop="filterByTag(tag)"
              >{{ tag }}</span>
              <span v-if="tagsOf(n.connectionId).length > 2" class="ex-tag more" :title="tagsOf(n.connectionId).slice(2).join(', ')">
                +{{ tagsOf(n.connectionId).length - 2 }}
              </span>
            </span>
            <span
              v-if="n.type === 'connection' && n.ent && accessUntil(n.ent.profile)" class="ex-tag ex-until"
              :title="n.ent.profile?.description || undefined"
            >{{ accessUntil(n.ent.profile) }}</span>
            <span v-if="n.type === 'connection' && n.ent?.profile?.pending_request" class="ex-tag ex-until">{{ $t('enterprise:tree.extensionPending') }}</span>
            <span v-if="n.count !== undefined" class="ex-count">{{ n.count }}</span>
            <span
              v-if="n.badge" class="ex-ixbadge" :class="badgeClass(n.badge)"
              :title="n.badge.disabled ? n.badge.healthTip! : n.badge.unused ? $t('explorer:indexes.unusedTitle') : [$t('explorer:indexes.shareTitle'), n.badge.healthTip].filter(Boolean).join('\n')"
            >{{ n.badge.text }}</span>
            <span v-if="n.changes" class="ex-changes" :title="$t('explorer:tree.projectChanges', { count: n.changes })">{{ n.changes }}</span>
            <span v-if="n.hint" class="ex-hint" :class="{ keep: n.hintKeep }" :title="n.hintTitle">{{ n.hint }}</span>
            <span v-if="n.codeLine" class="ex-codehit" :title="n.codeLine">{{ $t('explorer:filter.codeTag') }}</span>
            <span v-if="n.type === 'connerr'" class="ex-connerr-actions">
              <button class="ex-connerr-btn" :disabled="conns.live[n.connectionId]?.status === 'connecting'" @click.stop="retryConnect(n.connectionId!)">{{ $t('explorer:tree.retry') }}</button>
              <button class="ex-connerr-btn" @click.stop="explainError(n.connectionId!)">{{ $t('explorer:tree.whatsWrong') }}</button>
            </span>
          </span>
        </template>
      </el-tree-v2>
    </div>
    <ContextMenu v-if="menu" :x="menu.x" :y="menu.y" :items="menu.items" @close="menu = null" />
    <DropIndexDialog v-if="droppingIndex" :target="droppingIndex" @close="droppingIndex = null" />
    <RenameDialog v-if="renaming" :target="renaming" @close="renaming = null" />
    <ConnectionProblemDialog v-if="problemFor" :connection-id="problemFor" @close="problemFor = null" @retry="retryConnect(problemFor!)" />
    <template v-if="ENTERPRISE_ENABLED">
      <EnterpriseSignInDialog />
      <EnterpriseAccessDialog />
    </template>
    <CloneTableDialog v-if="cloning" :connection-id="cloning.connectionId" :database="cloning.database" :object="cloning.object" @close="cloning = null" />
    <VectorMapDialog v-if="vectorMapping" :connection-id="vectorMapping.connectionId" :database="vectorMapping.database" :object="vectorMapping.object" @close="vectorMapping = null" />
    <VectorSearchDialog v-if="vectorSearching" :connection-id="vectorSearching.connectionId" :database="vectorSearching.database" :object="vectorSearching.object" @close="vectorSearching = null" />
    <CreateDatabaseDialog v-if="creatingDatabase" :connection-id="creatingDatabase" @close="creatingDatabase = null" />
    <GenerateDataDialog v-if="generatingData" :connection-id="generatingData.connectionId" :database="generatingData.database" :table="generatingData.table" @close="generatingData = null" />
    <DbDocsDialog />
    <SchedulerDialogs />
    <ConnStringDialog />
    <DatabasePropertiesDialog v-if="dbProperties" :connection-id="dbProperties.connectionId" :database="dbProperties.database" @close="dbProperties = null" />
    <SchemaDialog
      v-if="schemaDialog" :connection-id="schemaDialog.connectionId" :database="schemaDialog.database" :mode="schemaDialog.mode" :schema="schemaDialog.schema"
      @done="loadDatabase(schemaDialog!.connectionId, schemaDialog!.database, true)" @close="schemaDialog = null"
    />
    <Teleport to="body">
      <div v-if="tip" class="ex-tip" :style="{ left: `${tip.x}px`, top: `${tip.y}px` }">{{ tip.text }}</div>
    </Teleport>
    <ImportConnectionsDialog v-if="importing" :initial-source="importSource" @close="importing = false; importSource = null" />
    <SampleDatabases />
    <ImportSuggestion @import="(s) => { importSource = s; importing = true; }" />
    <SupportReminder />
    <TelemetryConsent />
    <UpdateNotice />
  </div>
</template>

<style scoped>
.ex { display: flex; flex-direction: column; min-height: 0; height: 100%; }
.ex-changes {
  flex: none; min-width: 14px; height: 14px; padding: 0 4px; margin-left: 4px; box-sizing: border-box; border-radius: 7px;
  background: color-mix(in srgb, var(--nm-git-modified) 30%, transparent); color: var(--nm-git-modified); font-size: 10px; line-height: 14px; text-align: center;
}
.ex-header { display: flex; align-items: center; gap: 2px; height: 35px; padding: 0 8px 0 20px; flex-shrink: 0; }
.ex-filter { padding: 0 8px 6px; flex-shrink: 0; }
.ex-filter-hint { padding: 3px 2px 0; font-size: 11px; color: var(--nm-text-dim); }
/* "En el código": the filter also looks in definitions. */
.ex-codebtn {
  display: inline-flex; align-items: center; height: 18px; padding: 0 4px; margin-right: -2px;
  font: 600 10.5px var(--nm-mono); color: var(--nm-text-muted); background: transparent;
  border: 1px solid transparent; border-radius: 3px; cursor: pointer;
}
.ex-codebtn:hover { color: var(--nm-text-strong); }
.ex-codebtn.on { color: var(--nm-text-strong); border-color: var(--ide-focus); background: color-mix(in srgb, var(--ide-focus) 18%, transparent); }
/* An object the filter found by its code: a small tag, the line as its tooltip. */
.ex-codehit {
  flex-shrink: 0; margin-left: 4px; padding: 0 4px; border-radius: 3px; font-size: 10px; line-height: 14px;
  color: var(--nm-syn-type); background: color-mix(in srgb, var(--nm-syn-type) 14%, transparent);
}
.ex-tagbar { display: flex; align-items: center; gap: 6px; margin-top: 6px; font-size: 11.5px; color: var(--nm-text-dim); }
.ex-tagbar .ex-tag { cursor: default; }
.ex-tagbar-all {
  margin-left: auto; padding: 0; border: 0; background: none; font: inherit; cursor: pointer;
  color: var(--nm-link);
}
.ex-tagbar-all:hover { text-decoration: underline; }
.ex-tree { flex: 1; min-height: 0; overflow: hidden; }
.ex-empty { padding: 16px 20px; }
/* The whole row drags and takes drops, not just the label. */
.ex-node { flex: 1; align-self: stretch; display: flex; align-items: center; gap: 5px; min-width: 0; font-size: 13px; padding-right: 8px; }
.ex-node[draggable='true'] { -webkit-user-drag: element; }
.ex-node.picked { background: var(--ide-selection); border-radius: 2px; box-shadow: -8px 0 0 var(--ide-selection); }
.ex-node.status { color: var(--nm-text-dim); font-style: italic; font-size: 12px; }
.ex-node.status.error { color: var(--nm-danger); font-style: normal; }
.ex-node.connection { font-weight: 600; color: var(--nm-text-strong); }
.ex-node.group { color: var(--nm-text-strong); }
.ex-node.drop-here { outline: 1px dashed var(--ide-focus); outline-offset: 1px; border-radius: 2px; }
/* Insertion line: where the item lands, at the target's indentation. */
.ex-node.drop-before, .ex-node.drop-after { position: relative; }
.ex-node.drop-before::after, .ex-node.drop-after::after {
  content: ''; position: absolute; left: 0; right: 0; height: 2px; pointer-events: none;
  background: var(--ide-focus); border-radius: 1px;
}
.ex-node.drop-before::after { top: 0; }
.ex-node.drop-after::after { bottom: 0; }
.ex-tree.drop-root { outline: 1px dashed var(--ide-focus); outline-offset: -3px; }
.ex-label { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.ex-tags { display: inline-flex; gap: 3px; flex-shrink: 0; margin-left: 6px; }
.ex-tag {
  padding: 0 5px; border-radius: 8px; font-size: 10px; line-height: 15px; cursor: pointer; white-space: nowrap;
  color: var(--t); border: 1px solid color-mix(in srgb, var(--t) 60%, transparent);
  background: color-mix(in srgb, var(--t) 14%, transparent);
}
.ex-tag:hover { background: color-mix(in srgb, var(--t) 28%, transparent); }
.ex-tag.more { --t: var(--nm-text-dim); cursor: default; }
.ex-tag.ex-file { --t: var(--ide-focus); cursor: default; flex-shrink: 0; margin-left: 6px; }
.ex-tag.ex-file:hover { background: color-mix(in srgb, var(--t) 14%, transparent); }
.ex-tag.ex-way { --t: var(--nm-text-dim); cursor: default; flex-shrink: 0; margin-left: 6px; }
.ex-tag.ex-way:hover { background: color-mix(in srgb, var(--t) 14%, transparent); }
.ex-tip {
  position: fixed; z-index: 3000; max-width: min(520px, calc(100vw - 24px)); padding: 5px 9px; border-radius: 4px;
  font-size: 12px; line-height: 1.4; overflow-wrap: anywhere; pointer-events: none;
  color: var(--nm-text-strong); background: var(--nm-bg-elev); border: 1px solid var(--nm-border-soft);
  box-shadow: 0 4px 14px rgba(0, 0, 0, 0.35);
}
.ex-hint { color: var(--nm-text-muted); font-size: 11.5px; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
/* A vector index's tag keeps up to half the row: its distance stays in view
   at the sidebar's usual width, the name gives way first (both whole on hover). */
.ex-hint.keep { flex-shrink: 0; max-width: 50%; }
.ex-label.keep { min-width: 4em; }
.ex-count { color: var(--nm-text-muted); font-size: 11px; }
.ex-ic { flex-shrink: 0; color: var(--nm-text-dim); font-size: 14px; }
.ex-ic.f { color: var(--nm-folder-2); }
.ex-ic.g { color: var(--nm-folder); }
.ex-ic.s { color: #9cb4d8; }
/* Flat mode: the object's schema, dim before its name. */
.ex-qual { color: var(--nm-text-muted); }
.ex-ic.q { color: var(--nm-accent-2); }
.ex-ic.o { color: var(--nm-syn-type); }
.ex-ic.pk { color: var(--nm-syn-code); }
.ex-ic.fk { color: #8ab4f8; }
.ex-ic.ix { color: var(--nm-text-dim); }
.ex-ixbadge { flex: none; margin-left: 6px; padding: 0 5px; border-radius: 8px; font-size: 10px; line-height: 15px; background: color-mix(in srgb, var(--nm-accent) 18%, transparent); color: var(--nm-text); }
.ex-ixbadge.unused { background: color-mix(in srgb, var(--nm-danger) 22%, transparent); color: var(--nm-danger); }
.ex-ixbadge.disabled { background: color-mix(in srgb, var(--nm-text-dim) 22%, transparent); color: var(--nm-text-dim); }
.ex-ixbadge.h-good { background: color-mix(in srgb, var(--nm-success) 20%, transparent); color: var(--nm-success); }
.ex-ixbadge.h-warn { background: color-mix(in srgb, var(--nm-warning) 22%, transparent); color: var(--nm-warning); }
.ex-ixbadge.h-bad { background: color-mix(in srgb, var(--nm-danger) 22%, transparent); color: var(--nm-danger); }
.ex-ic.err { color: var(--nm-danger); }
/* A connection that couldn't connect: its banner, and last time's tree, muted. */
.ex-node.connerr { color: var(--nm-danger); font-size: 12px; }
.ex-node.connerr .ex-label { flex: 1; min-width: 0; }
.ex-connerr-actions { flex: none; display: flex; gap: 6px; }
.ex-connerr-btn {
  padding: 0; border: 0; background: none; font: inherit; font-size: 12px; cursor: pointer; white-space: nowrap;
  color: var(--nm-link);
}
.ex-connerr-btn:hover { text-decoration: underline; }
.ex-connerr-btn:disabled { opacity: .5; cursor: default; text-decoration: none; }

.ex-ic.mg { color: var(--nm-text-dim); }
.ex-ic.mg.running { color: var(--nm-accent); }
.ex-ic.mg.done { color: var(--nm-success); }
.ex-ic.mg.failed { color: var(--nm-danger); }
.ex-ic.mg.interrupted, .ex-ic.mg.cancelled { color: var(--nm-warning); }
.ex-ic.mg.elsewhere { opacity: 0.6; }
.ex-node.off .ex-label { opacity: .55; }
.ex-node.srvnote .ex-label { color: var(--nm-text-dim); font-size: 11.5px; }
.ex-node.srvsystem .ex-label { color: var(--nm-link); font-size: 11.5px; }
.ex-node.keymore, .ex-node.objmore { color: var(--nm-link); cursor: pointer; }
.ex-node.keymore:hover .ex-label, .ex-node.objmore:hover .ex-label { text-decoration: underline; }
.ex-node.keymore .ex-label, .ex-node.objmore .ex-label { flex-shrink: 0; }
/* A key's type, as Redis names it. */
.ex-ktype {
  flex-shrink: 0; min-width: 30px; padding: 0 3px; border-radius: 3px; box-sizing: border-box; text-align: center;
  font: 600 9px/14px var(--nm-font-mono, ui-monospace, monospace); letter-spacing: 0.02em;
  color: #fff; background: #6b7280;
}
.ex-ktype.string { background: #3f7fbf; }
.ex-ktype.hash { background: #a0522d; }
.ex-ktype.list { background: #2e8b57; }
.ex-ktype.set { background: #8a4fbf; }
.ex-ktype.zset { background: #b8860b; }
.ex-ktype.stream { background: #c0392b; }
.ex-ktype.json { background: #2f8f8f; }
.ex-conn-ic { position: relative; display: inline-flex; flex-shrink: 0; }
/* The connection's color: a frame around the engine logo (the dot is only status). */
/* The connection's color: a stripe on the row's left edge fading into the name.
 * Every connection row keeps the stripe's room, so rows with and without a
 * color line up. */
.ex-node.connection { padding-left: 6px; border-radius: 2px; }
.ex-node.connection.tinted {
  box-shadow: inset 3px 0 0 0 var(--c);
  background: linear-gradient(90deg, color-mix(in srgb, var(--c) 16%, transparent), transparent 60%);
}
/* Status dot on the logo's corner, ringed with the sidebar color:
 * green connected, red disconnected or failed. */
.ex-conn-dot {
  position: absolute; right: -3px; bottom: -2px;
  width: 8px; height: 8px; border-radius: 50%; box-sizing: border-box;
  background: var(--nm-danger); box-shadow: 0 0 0 1.5px var(--ide-sidebar);
}
.ex-conn-dot.connected { background: var(--nm-success); }
.ex-conn-dot.connecting { background: var(--nm-success); animation: ide-pulse 1.4s ease-in-out infinite; }
</style>

<style>
/* Light theme: icon colours with contrast on the light sidebar. */
html.light .ex-ic.s { color: #4a6b9a; }
html.light .ex-ic.fk { color: #2f6fd6; }
/* tag chips: their colour, darkened to read on the light sidebar */
html.light .ex-tag { color: color-mix(in srgb, var(--t) 62%, #000); }
.ex-scope {
  display: flex; gap: 2px; padding: 0 8px 6px;
}
.ex-scope button {
  flex: 1; min-width: 0; padding: 3px 6px; border: 1px solid var(--nm-border); border-radius: 4px;
  background: transparent; color: var(--nm-muted); font-size: 11px; cursor: pointer;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.ex-scope button.on { color: var(--nm-text-strong, inherit); background: var(--nm-hover, rgba(127, 127, 127, 0.15)); }
.ex-scope-off { color: var(--el-color-warning); margin-left: 4px; font-size: 9px; }
.ex-ent-on { color: var(--el-color-primary); }
.ex-node.entprofile .ex-label, .ex-node.entprofile .ex-hint { opacity: 0.6; }
.ex-ic.ent-locked { opacity: 0.6; }
.ex-until { --t: #6b7280; }
</style>
