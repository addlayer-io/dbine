// Databases running in local containers (Docker, Colima, OrbStack, Podman…):
// after the window opens, DBine looks for them in the background and offers
// to import the ones not saved yet (DockerSuggestion.vue). What decides what
// is offered lives here, without Vue, so it's tested on its own
// (dockerDetect.test.mjs).

/** Settings › General: look for them at startup (on by default). */
export const DOCKER_AUTO = 'docker.autoDetect';
/** Containers the user said not to ask about again (`dismissKey`). */
export const DOCKER_DISMISSED = 'docker.dismissed';

/** A container as the import scan lists it (import_connections_scan). */
export interface DockerItem {
  key: string;
  name: string;
  driver: string;
  port: number;
  source_kind: string;
  unsupported: string | null;
  existing: string | null;
}

/** What remembers a container: its name, engine and port. A new container,
 *  or the same name with another engine or port, is asked about again. */
export function dismissKey(i: Pick<DockerItem, 'name' | 'driver' | 'port'>): string {
  return `${i.name}|${i.driver}|${i.port}`;
}

/** What the startup offer lists: importable, not saved, not dismissed. */
export function offered<T extends DockerItem>(items: T[], dismissed: readonly string[]): T[] {
  const off = new Set(dismissed);
  return items.filter((i) => !i.unsupported && !i.existing && !off.has(dismissKey(i)));
}

/** The dismissed list after the offer is answered: with "don't ask again"
 *  every container shown that wasn't imported is added (imported ones are
 *  saved now, so they aren't offered anyway). */
export function afterAnswer(
  dismissed: readonly string[],
  shown: readonly Pick<DockerItem, 'key' | 'name' | 'driver' | 'port'>[],
  imported: readonly string[],
  dontAsk: boolean,
): string[] {
  if (!dontAsk) return [...dismissed];
  const keep = new Set(dismissed);
  for (const i of shown) if (!imported.includes(i.key)) keep.add(dismissKey(i));
  return [...keep];
}

/** The checkbox for every row: all, some (indeterminate) or none picked. */
export function pickState(picked: ReadonlySet<string>, items: readonly { key: string }[]): 'all' | 'some' | 'none' {
  const n = items.filter((i) => picked.has(i.key)).length;
  if (n === 0) return 'none';
  return n === items.length ? 'all' : 'some';
}

/** Another dialog or message box is on screen: the offer waits, it never
 *  stacks over one. Element Plus keeps closed overlays hidden in the page. */
export function anotherDialogOpen(doc: Pick<Document, 'querySelectorAll'> = document): boolean {
  return [...doc.querySelectorAll<HTMLElement>('.el-overlay')].some((el) => el.style.display !== 'none' && !el.hidden);
}
