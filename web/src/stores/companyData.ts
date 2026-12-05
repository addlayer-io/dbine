// What goes from the window when DBine Enterprise's access ends (the backend
// deletes its own stores; this is the part that lives in the UI).

/** A DBine Enterprise (managed) connection's id. */
export const isCompanyId = (id: string | null | undefined): boolean => !!id && id.startsWith('ent-');

interface Tagged {
  company?: boolean;
  companyConnection?: string;
  companyDatabase?: string;
  /** What the assistant's tools read on `companyConnection`. */
  tools?: { database?: string }[];
}

/** A tool line of an answer, from the backend's `ai-tool` event. */
export function toolLine(e: { label: string; ok: boolean; database?: string; detail?: string }) {
  return {
    label: e.label,
    ok: e.ok,
    ...(e.database !== undefined ? { database: e.database } : {}),
    ...(e.detail ? { detail: e.detail } : {}),
  };
}

/** Whether a conversation used a company connection. */
export const usedCompany = (messages: Tagged[]): boolean => messages.some((m) => m.company);

/** The archive without the conversations that used a company connection. */
export function withoutCompanyChats<T extends { messages: Tagged[] }>(list: T[]): T[] {
  return list.filter((c) => !usedCompany(c.messages));
}

/** What the person lost of the company when they keep the rest. */
export interface Lost {
  /** Whole managed connections (`ent-…`). */
  connections: string[];
  /** Databases of one connection: these, and every one not in `keep` when it is a list. */
  databases: { connection_id: string; databases: string[]; keep: string[] | null }[];
}

/** Whether `database` of a connection is one that was lost. An unnamed one (the
 *  connection's default) counts: it can be the one that went. */
export function databaseLost(lost: Lost, connectionId: string, database: string): boolean {
  if (lost.connections.includes(connectionId)) return true;
  return lost.databases.some(
    (d) => d.connection_id === connectionId
      && (!database || d.databases.includes(database) || (d.keep !== null && !d.keep.includes(database))),
  );
}

/** Whether a conversation quoted something of what was lost: the database it
 *  was asked about, or one a tool read. A conversation tagged only as
 *  "company" (older, without which connection) goes too. */
export function usedLost(messages: Tagged[], lost: Lost): boolean {
  return messages.some((m) => {
    if (!m.company) return false;
    const conn = m.companyConnection;
    return !conn
      || databaseLost(lost, conn, m.companyDatabase ?? '')
      || !!m.tools?.some((t) => t.database !== undefined && databaseLost(lost, conn, t.database));
  });
}

/** The archive without the conversations that quoted what was lost. */
export function withoutLostChats<T extends { messages: Tagged[] }>(list: T[], lost: Lost): T[] {
  return list.filter((c) => !usedLost(c.messages, lost));
}

/** A loss the backend keeps until a window says it forgot it: its events are
 *  one-time, and a purge at startup can send them before anyone listens. */
export interface PendingLoss extends Lost {
  id: string;
  /** The whole access ended. */
  all: boolean;
}

/** The kept chats, as `forgetStored` needs them. `available: false`: the vault
 *  can't be read now, so nothing is known to be clean. */
export interface ChatStore {
  /** The window that owns the saved conversation. */
  primary: boolean;
  archive: () => Promise<{ available: boolean; list: { messages: Tagged[] }[] }>;
  setArchive: (list: { messages: Tagged[] }[]) => Promise<boolean>;
  conversation: () => Promise<{ available: boolean; messages: Tagged[] }>;
  deleteConversation: () => Promise<boolean>;
}

/** Removes from the kept chats what `loss` took. `true`: all of them are
 *  clean, so the loss can be acknowledged. */
export async function forgetStored(loss: PendingLoss, store: ChatStore): Promise<boolean> {
  const gone = (messages: Tagged[]) => (loss.all ? usedCompany(messages) : usedLost(messages, loss));
  const archive = await store.archive();
  if (!archive.available) return false;
  const keep = archive.list.filter((c) => !gone(c.messages));
  if (keep.length !== archive.list.length && !(await store.setArchive(keep))) return false;
  if (!store.primary) return false;
  const conversation = await store.conversation();
  if (!conversation.available) return false;
  return !gone(conversation.messages) || store.deleteConversation();
}
