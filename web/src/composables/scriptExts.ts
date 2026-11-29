import type { DriverInfo, Language } from '../api/types';

// Script files' extensions: which ones open as scripts, the editor's
// language and dialect for each when no engine says it, and which engines
// they fit (the backend's library.rs: SCRIPT_EXTS, script_ext,
// engines_for_ext).

/** Extensions opened as scripts (mirrors the backend's SCRIPT_EXTS). */
export const SCRIPT_EXTS = ['sql', 'cql', 'js', 'json', 'txt', 'redis', 'cypher', 'flux', 'ksql', 'n1ql', 'psql', 'q', 'dax', 'ahnlich', 'ahnlich-ai', 'graphql', 'gql'];

export const extOf = (path: string) => {
  const name = path.slice(path.lastIndexOf('/') + 1);
  const i = name.lastIndexOf('.');
  return i > 0 ? name.slice(i + 1).toLowerCase() : '';
};

export const isScriptFile = (path: string) => SCRIPT_EXTS.includes(extOf(path));

/** The editor's language for a file when no engine says it. */
export function languageForExt(ext: string): Language | undefined {
  switch (ext) {
    case 'sql': case 'psql': case 'ksql': case 'n1ql': return 'sql';
    case 'cql': return 'cql';
    case 'js': case 'json': return 'json';
    // KDB+'s q and Ahnlich's languages go by Redis's highlighting; the
    // editor tells them by their dialect (`dialectForExt`).
    case 'redis': case 'q': case 'ahnlich': case 'ahnlich-ai': return 'redis';
    case 'cypher': return 'cypher';
    case 'flux': return 'flux';
    case 'dax': return 'dax';
    case 'graphql': case 'gql': return 'graphql';
    default: return undefined;
  }
}

/** The editor's dialect for a file when no engine says it ('' for none). */
export function dialectForExt(ext: string): string {
  return ['q', 'ahnlich', 'ahnlich-ai'].includes(ext) ? ext : '';
}

/** Whether a script file's extension fits the engine it would run on
 *  (the backend's engines_for_ext, by query language). `.txt` fits any. */
export function extFitsDriver(ext: string, d: DriverInfo | undefined): boolean {
  if (!d || ext === 'txt' || !SCRIPT_EXTS.includes(ext)) return true;
  switch (ext) {
    case 'js': case 'json': return d.language === 'json';
    case 'cql': return d.language === 'cql';
    case 'redis': return d.language === 'redis' && !['q', 'ahnlich', 'ahnlich-ai'].includes(d.dialect);
    case 'q': case 'ahnlich': case 'ahnlich-ai': return d.dialect === ext;
    case 'cypher': return d.language === 'cypher';
    case 'flux': return d.language === 'flux';
    case 'dax': return d.language === 'dax';
    case 'graphql': case 'gql': return d.language === 'graphql';
    default: return d.language === 'sql';
  }
}
