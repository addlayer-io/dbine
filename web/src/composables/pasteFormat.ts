import type { EditorState } from '@codemirror/state';
import { syntaxTree } from '@codemirror/language';

// Format on paste (setting `editor.format.onPaste`, off by default): which
// pastes the editor may format. A paste that may not stays a plain paste.

/** Longer than this, a paste is pasted as copied (no formatter run on it). */
export const PASTE_FORMAT_MAX = 100_000;

/** Text worth formatting: more than one line, up to the cap. */
export function shouldFormatPaste(text: string): boolean {
  return text.length <= PASTE_FORMAT_MAX && text.replace(/\s+$/, '').includes('\n');
}

/** Whether `pos` is inside a string or a comment. Lezer grammars name them
 *  `String`, `LineComment`; stream languages (q, DAX) by their highlighting
 *  tag, `string`, `comment`. */
export function inStringOrComment(state: EditorState, pos: number): boolean {
  return /string|comment/i.test(syntaxTree(state).resolveInner(pos, -1).name);
}

/** Where a formatted paste goes: the one selection, or null (several
 *  cursors, or a paste into a string or a comment: a plain paste). */
export function pasteRange(state: EditorState): { from: number; to: number } | null {
  if (state.selection.ranges.length !== 1) return null;
  const { from, to } = state.selection.main;
  return inStringOrComment(state, from) ? null : { from, to };
}
