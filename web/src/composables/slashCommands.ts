// The editor's "/" commands: typing `/` and a letter at the start of an empty
// line opens a menu (`/ai <request>`, `/explain`, `/fix`, `/optimize`,
// `/format`, `/plan`). The menu never fires on a slash inside code, and it is
// off in the consoles where a line may start with one (see `slashAvailable`).
// ⌘K / Ctrl+K opens the same menu on every engine, with no symbol typed.

export type SlashId = 'ai' | 'explain' | 'fix' | 'optimize' | 'format' | 'plan';

/** `arg`: takes the user's request after it (only `/ai`). */
export const SLASH_COMMANDS: { id: SlashId; arg: boolean }[] = [
  { id: 'ai', arg: true },
  { id: 'explain', arg: false },
  { id: 'fix', arg: false },
  { id: 'optimize', arg: false },
  { id: 'format', arg: false },
  { id: 'plan', arg: false },
];

/** Drivers whose consoles take a request path first (`/_cat/indices`,
 *  `/collections/x`) or a command line: a slash there is their syntax. */
const SLASH_SYNTAX = new Set([
  'elasticsearch', 'opensearch', 'opendistro', 'solr', 'qdrant', 'chroma', 'pinecone', 'couchdb', 'milvus', 'faiss',
]);

/** Whether the typed "/" menu applies to this engine. Oracle (and SQL*Plus)
 *  runs the buffer with a lone `/` on its own line. */
export function slashAvailable(driverId: string, dialect: string): boolean {
  return !SLASH_SYNTAX.has(driverId) && dialect !== 'oracle' && driverId !== 'oracle';
}

/** `before`: the line's text up to the cursor. The menu opens on `/` plus a
 *  letter alone on the line (a lone `/` only when `explicit`, from the
 *  shortcut). `from` is where the `/` sits in the line. */
export function slashTyping(before: string, explicit: boolean): { from: number; word: string } | null {
  const m = /^(\s*)\/([a-z]*)$/.exec(before);
  if (!m) return null;
  if (!m[2] && !explicit) return null;
  return { from: m[1].length, word: m[2] };
}

/** A whole line that is a command to run (on Enter): `/ai <request>`, or
 *  another command alone. Anything else stays text. */
export function slashRun(line: string): { id: SlashId; arg: string } | null {
  const m = /^\s*\/([a-z]+)(?:\s+(\S.*?))?\s*$/.exec(line);
  if (!m) return null;
  const cmd = SLASH_COMMANDS.find((c) => c.id === m[1]);
  if (!cmd) return null;
  const arg = m[2] ?? '';
  if (cmd.arg ? !arg : !!arg) return null;
  return { id: cmd.id, arg };
}
