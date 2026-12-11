import type { JobOutcome, ServerJob } from '../api/jobs';
import type { SchedulerItem, SchedulerKind } from '../api/scheduler';
import type { JobsEntry, SchedulerEntry } from '../stores/serverJobs';

// The shape of the explorer's "Administración" node (docs/server-jobs.md):
// what the server runs on its own (the scheduler's kinds of object and their
// objects, or just the jobs, and the scheduler's log) as tree nodes. Pure:
// the data and the translators come in, so it runs without the stores.

export type ManagementType = 'management' | 'srvkind' | 'srvjob' | 'srvitem' | 'srvlog' | 'srvsystem' | 'srvnote';

/** A job's icon: the same states as a saved migration's. */
export type JobState = 'running' | 'done' | 'failed' | 'interrupted' | 'none';

export interface ManagementNode {
  id: string;
  label: string;
  type: ManagementType | 'status';
  connectionId?: string;
  children?: ManagementNode[];
  count?: number;
  hint?: string;
  hintTitle?: string;
  status?: 'loading' | 'error' | 'empty';
  job?: ServerJob;
  jobState?: JobState;
  schedKind?: SchedulerKind;
  schedItem?: SchedulerItem;
  /** The node is a job or object that is switched off. */
  off?: boolean;
}

/** The inputs the tree is built from. */
export interface ManagementInput {
  connectionId: string;
  /** The connection's jobs, as last read. */
  entry: JobsEntry | undefined;
  /** The scheduler, where the engine's is managed whole. */
  scheduler: SchedulerEntry | undefined;
  /** The engine's own (system) jobs and objects show. */
  showSystem: boolean;
  t: (key: string, opts?: Record<string, unknown>) => string;
  tb: (msgid: string) => string;
}

export function jobState(job: ServerJob): JobState {
  if (job.running) return 'running';
  const o: JobOutcome | null = job.last_outcome;
  if (o === 'succeeded') return 'done';
  if (o === 'failed') return 'failed';
  if (o === 'running' || o === 'retrying') return 'running';
  if (o === 'canceled' || o === 'skipped') return 'interrupted';
  return 'none';
}

/** How many of the connection's jobs and scheduler objects are the engine's own. */
export function systemCount(entry: JobsEntry | undefined, scheduler: SchedulerEntry | undefined): number {
  const jobs = entry?.list?.jobs.filter((j) => j.system).length ?? 0;
  // The job kind's objects are the jobs again (read for what each may do).
  const items = Object.entries(scheduler?.items ?? {})
    .reduce((n, [key, k]) => n + (key === 'job' ? 0 : k.list?.items.filter((i) => i.system).length ?? 0), 0);
  return jobs + items;
}

const note = (parent: string, key: string, text: string): ManagementNode => ({ id: `x:${parent}:${key}`, label: text, type: 'srvnote' });
const status = (parent: string, key: string, s: 'loading' | 'error' | 'empty', label: string): ManagementNode =>
  ({ id: `x:${parent}:${key}`, label, type: 'status', status: s });

/** The "Administración" node of a connection, built from what was read. */
export function buildManagement(input: ManagementInput): ManagementNode {
  const { connectionId: cid, entry: e, scheduler: s, showSystem, t, tb } = input;
  const id = `mg:${cid}`;
  const node: ManagementNode = { id, label: t('explorer:tree.management'), type: 'management', connectionId: cid };

  const jobs = (): ServerJob[] => {
    const all = e?.list?.jobs ?? [];
    return showSystem ? all : all.filter((j) => !j.system);
  };
  const items = (kind: string): SchedulerItem[] => {
    const all = s?.items[kind]?.list?.items ?? [];
    return showSystem ? all : all.filter((i) => !i.system);
  };
  const jobNode = (job: ServerJob): ManagementNode => {
    const schedule = job.schedule ? tb(job.schedule) : t('scheduled:server.onDemand');
    return {
      id: `mgj:${cid}:${job.id}`, label: job.name, type: 'srvjob', connectionId: cid, job, jobState: jobState(job),
      off: !job.enabled,
      hint: job.enabled ? schedule : t('scheduled:server.disabled'),
      hintTitle: [job.description, job.group ? `${job.group} · ${schedule}` : schedule].filter(Boolean).join('\n'),
    };
  };
  const itemNode = (kind: SchedulerKind, item: SchedulerItem): ManagementNode => ({
    id: `mgi:${cid}:${kind.key}:${item.id}`, label: item.name, type: 'srvitem', connectionId: cid, schedKind: kind, schedItem: item,
    off: item.enabled === false,
    hint: item.system ? t('scheduled:server.system') : item.enabled === false ? t('scheduled:server.disabled') : undefined,
    hintTitle: item.description || undefined,
  });
  const jobRows = (parent: string): ManagementNode[] => {
    const out: ManagementNode[] = (e?.list?.notes ?? []).map((n, i) => note(parent, `n${i}`, tb(n)));
    const list = jobs();
    if (e?.list && !list.length && !e.list.notes?.length) out.push(status(parent, 'none', 'empty', t('scheduled:server.none')));
    for (const job of list) out.push(jobNode(job));
    return out;
  };

  const out: ManagementNode[] = [];
  if (e?.error) out.push(status(id, 'err', 'error', e.error));
  if (s?.error) out.push(status(id, 'serr', 'error', s.error));
  const info = s?.info;
  // Nothing read yet.
  if (!e || (e.loading && !e.list && !info)) {
    node.children = [...out, status(id, 'load', 'loading', t('common:loading'))];
    return node;
  }
  if (!info) {
    out.push(...jobRows(id));
  } else {
    (info.notes ?? []).forEach((n, i) => out.push(note(id, `in${i}`, tb(n))));
    // Jobs outside every kind (a driver without a "job" kind) stay listed.
    if (!info.kinds.some((k) => k.key === 'job') && e.list?.jobs.length) out.push(...jobRows(id));
    for (const k of info.kinds) {
      const kid = `mgk:${cid}:${k.key}`;
      const isJob = k.key === 'job';
      const ks = s!.items[k.key];
      const loaded = isJob ? !!e.list : !!ks?.list;
      const kind: ManagementNode = {
        id: kid, label: tb(k.label), type: 'srvkind', connectionId: cid, schedKind: k,
        count: loaded ? (isJob ? jobs().length : items(k.key).length) : undefined,
      };
      if (isJob) {
        kind.children = jobRows(kid);
      } else {
        const kids: ManagementNode[] = [];
        if (ks?.error) kids.push(status(kid, 'err', 'error', ks.error));
        (ks?.list?.notes ?? []).forEach((n, i) => kids.push(note(kid, `n${i}`, tb(n))));
        const list = items(k.key);
        for (const item of list) kids.push(itemNode(k, item));
        if (ks?.list && !list.length && !ks.list.notes?.length) kids.push(status(kid, 'none', 'empty', t('scheduled:server.noItems')));
        if (!ks?.list && !ks?.error) kids.push(status(kid, 'load', 'loading', t('common:loading')));
        kind.children = kids;
      }
      out.push(kind);
    }
  }
  const sys = systemCount(e, s);
  if (sys) {
    out.push({
      id: `mgs:${cid}`, label: showSystem ? t('scheduled:server.hideSystem', { count: sys }) : t('scheduled:server.showSystem', { count: sys }),
      type: 'srvsystem', connectionId: cid, hintTitle: info ? t('scheduled:server.systemObjectsHint') : t('scheduled:server.systemHint'),
    });
  }
  if (info?.logs) out.push({ id: `mgl:${cid}`, label: t('scheduled:server.log'), type: 'srvlog', connectionId: cid });
  node.children = out;
  return node;
}
