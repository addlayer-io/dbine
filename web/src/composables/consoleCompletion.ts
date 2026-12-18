import type { Completion, CompletionContext, CompletionResult } from '@codemirror/autocomplete';

/** The names an HTTP console request takes where the cursor is: the
 *  database's objects (indices, collections) or the connection's databases. */
export type ConsoleNames = 'objects' | 'databases';

export interface ConsoleNameResult extends CompletionResult {
  /** Which names the slot takes (the editor asks for them when empty). */
  names: ConsoleNames;
}

/** A request line up to the cursor: the method, then the path being typed
 *  (the consoles take the method in any case and the leading slash optional). */
const REQUEST = /^\s*(?:get|post|put|delete|head|patch)\s+(\S*)$/i;

/** Per engine: the path up to the segment that names an object, that
 *  segment captured (a path segment: no `/`, `?` or `,`). */
const PATHS: Record<string, { path: RegExp; names: ConsoleNames; api?: boolean }> = {
  // `GET /index/_search`, `GET /a,b/_search`; `/_cat` is the API.
  elasticsearch: { path: /^\/?(?:[^/?,]*,)*([^/?,]*)$/, names: 'objects', api: true },
  opensearch: { path: /^\/?(?:[^/?,]*,)*([^/?,]*)$/, names: 'objects', api: true },
  opendistro: { path: /^\/?(?:[^/?,]*,)*([^/?,]*)$/, names: 'objects', api: true },
  solr: { path: /^\/?(?:solr|api\/collections|api\/cores)\/([^/?,]*)$/, names: 'objects' },
  qdrant: { path: /^\/?collections\/([^/?,]*)$/, names: 'objects' },
  chroma: { path: /^\/?collections\/([^/?,]*)$/, names: 'objects' },
  pinecone: { path: /^\/?indexes\/([^/?,]*)$/, names: 'objects' },
  // `POST /db/_find`; `/_all_dbs` is the API.
  couchdb: { path: /^\/?([^/?,]*)$/, names: 'databases', api: true },
};

/** Faiss's commands that take an existing index as their first word
 *  (`create` names a new one; `list`, `restore` and `delete_backup` none). */
const FAISS = /^\s*(?:info|search|range_search|reconstruct|reconstruct_n|add|add_with_ids|update|remove_ids|drop_field|train|set|rename|drop|backup)\s+([^\s{]*)$/i;

/** Milvus names the collection in the body: `"collectionName": "‸`. */
const MILVUS_BODY = /"collectionName"\s*:\s*"([^"\\]*)$/;

const option = (label: string, apply: string): Completion =>
  apply === label ? { label, type: 'class', boost: 1 } : { label, type: 'class', boost: 1, apply };

/** The engine's index, collection or database names where its console
 *  request names one: Elasticsearch/OpenSearch's index and CouchDB's
 *  database right after the method, Solr's collection after `/solr/`,
 *  Qdrant's and Chroma's after `/collections/`, Pinecone's index after
 *  `/indexes/`, Milvus's collection in the body's `collectionName`, Faiss's
 *  index after a command that takes one (`search docs`). Null
 *  anywhere else; empty options when the slot is reached with no names
 *  known yet. */
export function consoleNameCompletion(
  ctx: CompletionContext,
  driverId: string,
  names: { objects: readonly string[]; databases: readonly string[] },
): ConsoleNameResult | null {
  const line = ctx.state.doc.lineAt(ctx.pos);
  const before = ctx.state.sliceDoc(line.from, ctx.pos);

  if (driverId === 'faiss') {
    const m = FAISS.exec(before);
    if (!m) return null;
    return {
      from: ctx.pos - m[1].length,
      options: names.objects.map((n) => option(n, n)),
      validFor: /^[^\s{]*$/,
      names: 'objects',
    };
  }

  if (driverId === 'milvus') {
    const m = MILVUS_BODY.exec(before);
    if (!m) return null;
    return {
      from: ctx.pos - m[1].length,
      options: names.objects.map((n) => option(n, JSON.stringify(n).slice(1, -1))),
      validFor: /^[^"\\]*$/,
      names: 'objects',
    };
  }

  const rule = PATHS[driverId];
  const request = rule && REQUEST.exec(before);
  if (!rule || !request) return null;
  const m = rule.path.exec(request[1]);
  if (!m || (rule.api && m[1].startsWith('_'))) return null;
  return {
    from: ctx.pos - m[1].length,
    options: names[rule.names].map((n) => option(n, encodeURIComponent(n))),
    validFor: /^[^/?,\s]*$/,
    names: rule.names,
  };
}
