import { reactive } from 'vue';
import { ElMessage } from 'element-plus';
import { api, errorMessage } from '../api/client';
import { findApi, type FindGroup, type FindHit, type FindOut } from '../api/find';
import { useLibraryStore } from '../stores/library';
import { isNotebookPath, useTabsStore } from '../stores/tabs';
import type { EditorSpot } from './findPreview';

// Find in files (FindInFilesSidebar.vue, docs/find-in-files.md): the panel's
// state, kept here so switching sidebar views keeps the search and its
// results, and opening a hit at its line.

export const findState = reactive({
  text: '',
  regex: false,
  caseSensitive: false,
  wholeWord: false,
  running: false,
  /** The last search's error (an invalid regular expression…), translated. */
  error: null as string | null,
  result: null as FindOut | null,
});

let seq = 0;

/** Search for `findState.text` with its options; an answer to an older
 *  search that comes in late is dropped (the backend stops that search). */
export async function runFind(): Promise<void> {
  const mine = ++seq;
  const text = findState.text;
  findState.error = null;
  if (!text) {
    findState.result = null;
    findState.running = false;
    return;
  }
  findState.running = true;
  try {
    const out = await findApi.find({ text, regex: findState.regex, case_sensitive: findState.caseSensitive, whole_word: findState.wholeWord });
    if (mine === seq) findState.result = out;
  } catch (e) {
    if (mine !== seq) return;
    findState.result = null;
    findState.error = errorMessage(e);
  } finally {
    if (mine === seq) findState.running = false;
  }
}

/** Stop the running search, here and in the backend (the panel closed). */
export function cancelFind() {
  if (!findState.running) return;
  seq++;
  findState.running = false;
  findApi.cancel().catch(() => {});
}

/** Editor tabs to select a hit in once their text is in (QueryView applies
 *  and removes the entry), by tab id. */
export const pendingReveal = reactive(new Map<string, EditorSpot>());

/** Open where a hit is, at its line with its match selected: a project's
 *  file or a saved query in its tab (a notebook just opens), a Library
 *  script in its edit dialog. */
export async function openHit(g: FindGroup, h: FindHit): Promise<void> {
  const tabs = useTabsStore();
  const spot: EditorSpot = { line: h.line, column: h.column, length: h.length };
  try {
    if (g.source === 'project') {
      tabs.openFile(g.project_id, g.path, false);
      if (isNotebookPath(g.path)) return;
      const t = tabs.tabs.find((x) => x.kind === 'file' && x.projectId === g.project_id && x.path === g.path);
      if (t) pendingReveal.set(t.id, spot);
    } else if (g.source === 'query') {
      tabs.openQuery(await api.getQuery(g.query_id), false);
      const t = tabs.tabs.find((x) => x.kind === 'query' && x.queryId === g.query_id);
      if (t) pendingReveal.set(t.id, spot);
    } else {
      const lib = useLibraryStore();
      await lib.load();
      const script = lib.items.find((s) => s.id === g.script_id);
      // Deleted since the search: the results are searched again.
      if (!script) return void runFind();
      lib.editing = { ...script, engines: [...script.engines] };
      lib.editingAt = spot;
    }
  } catch (e) {
    ElMessage.error(errorMessage(e));
  }
}
