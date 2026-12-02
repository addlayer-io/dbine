import { acceptHMRUpdate, defineStore } from 'pinia';
import { listen } from '@tauri-apps/api/event';
import { scheduledApi, type TaskItem, type TaskRun } from '../api/scheduled';
import { taskEstimate, type DurationEstimate } from '../composables/runEta';

// The scheduled tasks list (docs/scheduled-tasks.md), shared by the
// sidebar and the tasks' tabs. It reloads when a run or an edit changes it
// (`state-changed`), and every minute while something looks at it: a run
// the OS started writes to the state from another process.

let listening = false;

/** How many of a task's runs give its estimate (the median takes the successful ones). */
const ETA_RUNS = 50;
/** What a task's estimate was worked out from: its last run and that run's
 *  state. A new run, or one that ended, reads its runs again. */
const etaBasis = (item: TaskItem) => (item.last_run ? `${item.last_run.id}\u0000${item.last_run.status}` : '');

export const useScheduledStore = defineStore('scheduled', {
  state: () => ({
    items: [] as TaskItem[],
    loaded: false,
    loading: false,
    error: null as string | null,
    /** Each task's usual duration (#231): the median of its last successful
     *  runs, read from this computer's run history (no server involved). */
    etas: {} as Record<string, { basis: string; estimate: DurationEstimate | null }>,
  }),
  getters: {
    byId: (s) => (id: string | null) => (id ? s.items.find((t) => t.id === id) : undefined),
  },
  actions: {
    async load() {
      this.loading = true;
      try {
        this.items = await scheduledApi.list();
        this.error = null;
        void this.loadEtas();
      } catch (e) {
        this.error = String((e as { message?: unknown } | null)?.message ?? e);
      } finally {
        this.loading = false;
        this.loaded = true;
      }
      if (!listening) {
        listening = true;
        listen<{ kind: string }>('state-changed', (e) => {
          if (e.payload.kind === 'scheduled_task' || e.payload.kind === 'task_run') this.load();
        }).catch(() => { listening = false; });
      }
    },
    /** The estimates of the tasks whose last run changed since they were read. */
    async loadEtas() {
      await Promise.all(this.items.map(async (item) => {
        const basis = etaBasis(item);
        if (this.etas[item.id]?.basis === basis) return;
        if (!item.last_run) { this.etas[item.id] = { basis, estimate: null }; return; }
        try {
          this.noteRuns(item.id, await scheduledApi.runs(item.id, ETA_RUNS), basis);
        } catch { /* no estimate for it */ }
      }));
    },
    /** Keeps what a task's runs say of its duration (its tab reads them too). */
    noteRuns(taskId: string, runs: TaskRun[], basis?: string) {
      const item = this.byId(taskId);
      this.etas[taskId] = { basis: basis ?? (item ? etaBasis(item) : ''), estimate: taskEstimate(runs) };
    },
    upsert(item: TaskItem) {
      const i = this.items.findIndex((t) => t.id === item.id);
      if (i >= 0) this.items.splice(i, 1, item);
      else this.items.push(item);
      this.items.sort((a, b) => a.name.localeCompare(b.name));
    },
    drop(id: string) {
      this.items = this.items.filter((t) => t.id !== id);
    },
  },
});

if (import.meta.hot) import.meta.hot.accept(acceptHMRUpdate(useScheduledStore, import.meta.hot));
