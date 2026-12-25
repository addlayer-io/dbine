import type { OnConnectVar, SecretSource } from '../api/types';
import { draftFrom, emptyDraft, isExternal, missingInputs, sourceFrom, tokenKey, typedTokens, type SourceDraft } from './secretSources';

// The "On connect" section of the connection form (docs/connections.md#on-connect):
// statements every new session of the connection runs first, with `${NAME}`
// variables. The text and where each variable's value comes from are
// connection options (`on_connect`, `on_connect_vars`); a variable read from a
// secret manager has its definition in `secret_sources` under
// `on_connect.NAME`; a value typed in the form goes as the option
// `on_connect.NAME`, which the backend moves to the keychain (never saved in
// the config). Pure functions: the form and the tests.

export const TEXT_OPTION = 'on_connect';
export const VARS_OPTION = 'on_connect_vars';
export const FIELD_PREFIX = 'on_connect.';

/** The form's state of the "On connect" tab. */
export interface OnConnectState {
  text: string;
  /** Where each variable's value comes from, by name. */
  drafts: Record<string, SourceDraft>;
  /** Values typed for the variables kept in the keychain (empty: keep). */
  typed: Record<string, string>;
}

/** The longest setup text (the backend's `MAX_TEXT`). */
export const MAX_TEXT = 64 * 1024;

/** The secret-source field of a variable. */
export function fieldOf(name: string): string {
  return `${FIELD_PREFIX}${name}`;
}

const NAME = /^[A-Za-z_][A-Za-z0-9_]{0,63}$/;

/** A variable's name: a letter or `_`, then letters, digits and `_`. */
export function validName(name: string): boolean {
  return NAME.test(name);
}

/** The variables `${NAME}` / `${raw:NAME}` written in `text`, each once, in
 *  order (without reading quotes or comments: the backend's check says
 *  where one can't go). */
export function variablesOf(text: string): string[] {
  const out: string[] = [];
  for (const m of text.matchAll(/\$\{(?:raw:)?([^}\n]*)\}/g)) {
    const n = m[1];
    if (validName(n) && !out.includes(n)) out.push(n);
  }
  return out;
}

/** The setup a connection's options hold. */
export function readOnConnect(options: Record<string, string> | undefined): { text: string; vars: Record<string, OnConnectVar> } {
  const text = options?.[TEXT_OPTION] ?? '';
  let vars: Record<string, OnConnectVar> = {};
  try {
    const v = JSON.parse(options?.[VARS_OPTION] || '{}');
    if (v && typeof v === 'object' && !Array.isArray(v)) vars = v as Record<string, OnConnectVar>;
  } catch {
    vars = {};
  }
  return { text, vars };
}

/** The form's draft of a variable's source (the picker's state). */
export function draftForVar(v: OnConnectVar | undefined, source: SecretSource | undefined): SourceDraft {
  switch (v?.from) {
    case 'ask': return emptyDraft('ask');
    case 'env': return { ...emptyDraft('env'), env_name: v.name ?? '' };
    case 'source': return draftFrom(source);
    default: return emptyDraft('saved');
  }
}

/** How a draft reads the variable. */
export function varFromDraft(d: SourceDraft): OnConnectVar {
  if (d.kind === 'ask') return { from: 'ask' };
  if (d.kind === 'env') return { from: 'env', name: d.env_name.trim() };
  if (isExternal(d)) return { from: 'source' };
  return { from: 'keychain' };
}

/**
 * Write the setup into a config's options and sources: the text, how each
 * variable it uses is read, the definitions of those read from a secret
 * manager (and the tokens typed for them), and the values typed for those
 * kept in the keychain (`on_connect.NAME`; empty keeps the stored one).
 * An empty text writes nothing.
 */
export function writeOnConnect(
  options: Record<string, string>,
  sources: Record<string, SecretSource>,
  text: string,
  drafts: Record<string, SourceDraft>,
  typed: Record<string, string>,
): void {
  if (!text.trim()) return;
  options[TEXT_OPTION] = text;
  const vars: Record<string, OnConnectVar> = {};
  for (const name of variablesOf(text)) {
    const d = drafts[name] ?? emptyDraft('saved');
    const v = varFromDraft(d);
    vars[name] = v;
    const field = fieldOf(name);
    if (v.from === 'source') {
      const src = sourceFrom(d, field);
      if (src) {
        sources[field] = src;
        for (const [slot, val] of Object.entries(typedTokens(d))) options[tokenKey(field, slot)] = val;
      }
    } else if (v.from === 'keychain' && typed[name]) {
      options[field] = typed[name];
    }
  }
  if (Object.keys(vars).length) options[VARS_OPTION] = JSON.stringify(vars);
}

/** What a variable's source still needs (the env variable's name, a
 *  manager's inputs), as the source picker's input keys. */
export function missingForVar(d: SourceDraft | undefined): string[] {
  if (!d) return [];
  if (d.kind === 'env') return validEnvName(d.env_name) ? [] : ['env_name'];
  return missingInputs(d);
}

/** An environment variable's name as shells write it. */
export function validEnvName(n: string): boolean {
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(n.trim());
}

/** `snippet` added at the end of `text`, on a line of its own. */
export function appendSnippet(text: string, snippet: string): string {
  if (!text.trim()) return snippet;
  return `${text.replace(/\s*$/, '')}\n${snippet}`;
}
