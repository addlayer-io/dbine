import type { Completion, CompletionContext, CompletionResult } from '@codemirror/autocomplete';
import type { FunctionInfo } from '../api/types';

/** The names a command argument takes: Redis/Valkey/Dragonfly and etcd
 *  keys, Redis's search indexes, Ahnlich's stores. */
export type CommandNameKind = 'key' | 'index' | 'store';

export interface CommandNameResult extends CompletionResult {
  kind: CommandNameKind;
}

/** What an argument's name in the catalog's syntax takes. `newkey`, a
 *  store being created and the like take a new name: nothing offered. */
const KIND_OF: Record<string, CommandNameKind> = {
  key: 'key', source: 'key', destination: 'key', index: 'index', store: 'store',
};

/** The tokens of a command line: quoted strings (closed or not) and runs of
 *  other characters. */
const TOKEN = /"(?:[^"\\]|\\.)*"?|'[^']*'?|\S+/g;

/** An argument's name in the syntax: `key`, `<key>`. Null for anything else
 *  (an option, an alternative, a group). */
function argName(token: string): string | null {
  const m = /^<?([a-z][\w-]*)>?$/.exec(token);
  return m && !token.includes('|') ? m[1] : null;
}

interface Syntax {
  /** The required arguments, in order, before the first optional part. */
  positional: string[];
  /** The last positional repeats (`key [key ...]`). */
  repeats: boolean;
  /** A keyword followed by a name: `STREAMS key`, `IN store`. */
  after: Map<string, string>;
}

function syntaxOf(args: string): Syntax {
  const tokens = args.split(/\s+/).filter(Boolean);
  const positional: string[] = [];
  let i = 0;
  for (; i < tokens.length; i++) {
    const name = argName(tokens[i]);
    if (!name) break;
    positional.push(name);
  }
  const last = positional[positional.length - 1];
  const repeats = !!last && tokens[i] === `[${last}` && tokens[i + 1] === '...]';
  const after = new Map<string, string>();
  for (let j = 0; j + 1 < tokens.length; j++) {
    const word = tokens[j].replace(/^[[(]+/, '');
    const name = argName(tokens[j + 1]);
    if (/^[A-Z][A-Z.]*$/.test(word) && name && KIND_OF[name]) after.set(word, name);
  }
  return { positional, repeats, after };
}

const normal = (name: string) => name.replace(/\|/g, ' ').toLowerCase();
const PLAIN = /^[^\s"'\\]+$/;

/** The names a command console offers where the command under the cursor
 *  takes one, read from its syntax in the engine's command catalog: a key
 *  where it takes `key` (`GET ‸`, `DEL a ‸`, `XREAD … STREAMS ‸`), a
 *  search index where it takes `index` (`FT.SEARCH ‸`), a store where it
 *  takes `store` (`GETSTORE ‸`, Ahnlich's `… IN ‸`). etcd's `--flags` don't
 *  count as arguments. Null elsewhere, inside quotes and without a catalog;
 *  empty options when the slot is reached with no names known. */
export function commandNameCompletion(
  ctx: CompletionContext,
  catalog: readonly FunctionInfo[] | null | undefined,
  names: Partial<Record<CommandNameKind, readonly string[]>>,
): CommandNameResult | null {
  if (!catalog) return null;
  const line = ctx.state.doc.lineAt(ctx.pos);
  const before = ctx.state.sliceDoc(line.from, ctx.pos);
  if (/^\s*(?:#|\/\/)/.test(before)) return null;
  const tokens = before.match(TOKEN) ?? [];
  const typing = /\S$/.test(before);
  const word = typing ? tokens.pop() ?? '' : '';
  if (/^["']/.test(word)) return null;

  // The command: the longest catalog name the line starts with
  // (`OBJECT ENCODING`, `lease grant`).
  const commands = new Map<string, FunctionInfo>();
  for (const f of catalog) if (f.kind === 'command') commands.set(normal(f.name), f);
  let command: FunctionInfo | undefined;
  let words = 0;
  for (let n = Math.min(2, tokens.length); n > 0; n--) {
    const f = commands.get(tokens.slice(0, n).join(' ').toLowerCase());
    if (f) {
      command = f;
      words = n;
      break;
    }
  }
  if (!command) return null;
  const syntax = syntaxOf(command.args);
  const args = tokens.slice(words).filter((t) => !t.startsWith('--'));
  if (word.startsWith('--')) return null;

  const previous = args[args.length - 1]?.toUpperCase();
  let name = previous !== undefined ? syntax.after.get(previous) : undefined;
  if (!name) {
    const at = args.length;
    name = at < syntax.positional.length ? syntax.positional[at] : syntax.repeats ? syntax.positional[syntax.positional.length - 1] : undefined;
  }
  const kind = name ? KIND_OF[name] : undefined;
  if (!kind) return null;
  const options: Completion[] = (names[kind] ?? []).map((n) =>
    PLAIN.test(n) ? { label: n, type: 'variable', boost: 1 } : { label: n, type: 'variable', boost: 1, apply: JSON.stringify(n) });
  return { from: ctx.pos - word.length, options, validFor: /^[^\s"']*$/, kind };
}
