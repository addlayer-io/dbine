import type { Diagnostic } from '@codemirror/lint';
import { lintApi, type LintFinding, type LintRule } from '../api/lint';
import { t } from '../i18n';
import { useSettingsStore } from '../stores/settings';
import { findingDetail, serverFindings, type ServerSyntax } from './serverSyntax';

// "Calidad de código" (docs: the rule list per engine is in the report of
// src-tauri/src/lint). The analysis runs in Rust; this turns its findings
// into editor diagnostics and applies the switches from Settings.

/** State settings: the linter on/off, and the rules turned off. */
export const LINT_ENABLED = 'lint.enabled';
export const LINT_DISABLED = 'lint.disabled';

/** Rules checked in the editor itself, against the explorer's objects
 *  (composables/nameRefs.ts): listed in Configuración with the backend's. */
export const LOCAL_LINT_RULES: LintRule[] = [
  { id: 'unknown-table', severity: 'warning', groups: ['sql', 'cql'] },
  { id: 'unknown-column', severity: 'warning', groups: ['sql', 'cql'] },
];

/** A finding with its message, for the "Ver problemas" list. */
export interface LintProblem extends LintFinding {
  message: string;
}

export function lintMessage(f: LintFinding): string {
  return t(`lint:rules.${f.rule}.message`, { ...f.params, interpolation: { escapeValue: false } });
}

export function lintWhy(rule: string): string {
  return t(`lint:rules.${rule}.why`);
}

/** The hover text: the message, why it matters and how to fix it. */
function render(f: LintFinding, message: string): () => Node {
  return () => {
    const box = document.createElement('div');
    box.className = 'cm-lint-dbine';
    const head = document.createElement('div');
    head.textContent = message;
    head.style.fontWeight = '600';
    box.append(head);
    // The parser's or server's own words (a syntax error), as it gave them.
    const detail = findingDetail(f);
    if (detail) {
      const words = document.createElement('div');
      words.textContent = detail;
      Object.assign(words.style, { marginTop: '4px', maxWidth: '460px', fontFamily: 'var(--nm-mono, monospace)', fontSize: '11.5px', whiteSpace: 'pre-wrap', opacity: '0.85' });
      box.append(words);
    }
    const why = document.createElement('div');
    why.textContent = lintWhy(f.rule);
    why.style.marginTop = '4px';
    why.style.maxWidth = '460px';
    why.style.whiteSpace = 'normal';
    const id = document.createElement('div');
    id.textContent = t('lint:ruleId', { id: f.rule });
    id.style.marginTop = '4px';
    id.style.opacity = '0.6';
    id.style.fontSize = '11px';
    box.append(why, id);
    return box;
  };
}

/** The editor's lint source for a connection, or null when it's off.
 *  `onProblems` gets every run's result (for "Ver problemas"); `local` adds
 *  the editor's own findings (unknown names); `server`, the marks of
 *  "Verificar sintaxis", shown while the text is the one checked, even with
 *  the linter off and whatever rules are turned off. */
export function lintSourceFor(
  connectionId: string,
  onProblems: (p: LintProblem[]) => void,
  local?: ((doc: string) => LintFinding[]) | null,
  server?: ServerSyntax | null,
): ((doc: string) => Promise<Diagnostic[]>) | null {
  const settings = useSettingsStore();
  const on = settings.get<boolean>(LINT_ENABLED, true);
  if (!connectionId || (!on && !server)) {
    onProblems([]);
    return null;
  }
  const off = new Set(settings.get<string[]>(LINT_DISABLED, []));
  return async (doc: string) => {
    let found: LintFinding[] = [];
    if (on) {
      try {
        // The `syntax` rule off: the backend doesn't parse at all.
        found = await lintApi.lint(connectionId, doc, off.has('syntax'));
      } catch {
        // A connection whose driver isn't installed, a deleted one…: no marks.
        found = [];
      }
      if (local) found = [...found, ...local(doc)];
      found = found.filter((f) => !off.has(f.rule));
    }
    found = [...found, ...serverFindings(server ?? null, doc)].sort((a, b) => a.start - b.start);
    const problems = found.map((f) => ({ ...f, message: lintMessage(f) }));
    onProblems(problems);
    return problems.map((f) => {
      const from = Math.min(f.start, doc.length);
      return {
        from,
        to: Math.min(Math.max(f.end, from), doc.length),
        severity: f.severity,
        source: f.rule,
        message: f.message,
        renderMessage: render(f, f.message),
      };
    });
  };
}
