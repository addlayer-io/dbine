import { invoke } from '@tauri-apps/api/core';

// Find in files (src-tauri/src/commands/find_in_files.rs, docs/find-in-files.md):
// a text or a regular expression over the projects' files, the Library and
// the saved queries.

export interface FindArgs {
  text: string;
  regex: boolean;
  case_sensitive: boolean;
  whole_word: boolean;
}

/** Where a group of hits is. */
export type FindSource =
  | { source: 'project'; project_id: string; path: string }
  | { source: 'library'; script_id: string; name: string; folder: string }
  | { source: 'query'; query_id: string; connection_id: string; database: string; name: string };

/** `line` and `column` 1-based; `column`, `length` and `preview_at` in UTF-16 units. */
export interface FindHit {
  line: number;
  column: number;
  length: number;
  preview: string;
  preview_at: number;
}

export type FindGroup = FindSource & { hits: FindHit[] };

export interface FindOut {
  groups: FindGroup[];
  /** Every hit returned. */
  hits: number;
  /** It stopped early (5,000 hits, or the time limit): there may be more. */
  truncated: boolean;
  /** It stopped at its time limit. */
  timed_out: boolean;
}

export const findApi = {
  /** A new search from this window stops the one it had running. */
  find: (args: FindArgs) => invoke<FindOut>('find_in_files', { args }),
  /** Stop this window's running search. */
  cancel: () => invoke<void>('find_in_files_cancel'),
};
