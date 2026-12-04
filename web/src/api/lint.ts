import { invoke } from '@tauri-apps/api/core';

// "Calidad de código": the editor's linter. Mirrors src-tauri/src/lint and
// src-tauri/src/commands/lint.rs.

export type LintSeverity = 'error' | 'warning' | 'info';

export type LintGroup =
  | 'sql' | 'tsql' | 'postgres' | 'mysql' | 'oracle' | 'influxql' | 'cql'
  | 'mongodb' | 'couchdb' | 'search' | 'redis' | 'etcd' | 'cypher' | 'dax'
  | 'qdrant' | 'chroma' | 'milvus' | 'pinecone' | 'weaviate' | 'ahnlich' | 'lancedb'
  | 'helixdb';

export interface LintRule {
  id: string;
  severity: LintSeverity;
  groups: LintGroup[];
}

/** A problem: `start`/`end` are indices into the editor's text. */
export interface LintFinding {
  rule: string;
  severity: LintSeverity;
  start: number;
  end: number;
  line: number;
  /** Values its message shows (`{{fn}}`, `{{table}}`…). */
  params: Record<string, string>;
}

/** A statement the server parsed, at the checked text's positions (UTF-16). */
export interface CheckedUnit {
  start: number;
  end: number;
  line: number;
}

/** "Verificar sintaxis": what the server's parser found (rule
 *  `syntax-server`). `supported: false`: the engine (or an older driver host
 *  or Bastion) has no server check. */
export interface SyntaxCheck {
  supported: boolean;
  findings: LintFinding[];
  /** The statements the server really parsed; the others weren't checked
   *  (DDL where parsing could run it, a parse-mode switch, a block). Empty
   *  from an older driver host or Bastion: unknown. */
  checked: CheckedUnit[];
  /** The statements the check left out on purpose, with why. */
  skipped: SkippedUnit[];
}

/** A statement the check left out, at the checked text's positions
 *  (UTF-16), and why: a backend message, in Spanish (`tb()` translates it). */
export interface SkippedUnit {
  start: number;
  end: number;
  line: number;
  reason: string;
}

export const lintApi = {
  /** `skipSyntax`: the `syntax` rule is off, so the parse is skipped. */
  lint: (connectionId: string, sql: string, skipSyntax = false) =>
    invoke<LintFinding[]>('lint_script', { args: { connection_id: connectionId, sql, skip_syntax: skipSyntax } }),
  rules: () => invoke<LintRule[]>('lint_rules'),
  /** The server parses `sql` without running any of it. */
  checkSyntax: (connectionId: string, database: string, sql: string) =>
    invoke<SyntaxCheck>('check_syntax', { args: { connection_id: connectionId, database, sql } }),
};
