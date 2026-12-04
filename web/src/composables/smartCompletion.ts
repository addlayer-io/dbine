// The smarter SQL completion as CodeEditor.vue wires it: `*` expansion (Tab,
// a completion item, the `select-star` quick fix), JOIN conditions and
// related tables from foreign keys, automatic aliases, INSERT/UPDATE column
// lists, procedures after EXEC/CALL and the signature tooltip. The logic
// lives in the pure modules it imports; this one binds them to an editor:
// its props (through `SmartEditor`), its requests to the host (`needSchema`,
// `needRoutine`, `needColumns`, each asked once) and the list reopening when
// what was asked for arrives. SQL and CQL editors only.
import { pickedCompletion, snippet, startCompletion, type Completion, type CompletionContext, type CompletionResult } from '@codemirror/autocomplete';
import type { Diagnostic } from '@codemirror/lint';
import { StateEffect, StateField, type EditorState, type Extension, type Text } from '@codemirror/state';
import { EditorView, showTooltip, type Tooltip } from '@codemirror/view';
import type { FunctionInfo, FunctionKind, RoutineSignature } from '../api/types';
import { autoAlias } from './autoAlias';
import { columnListAt, insertSnippet, updateSnippet, writableColumns } from './columnLists';
import { metaIndex, type MetaIndex, type TableMeta } from './completionMeta';
import { procedureCompletion, type FunctionIndex } from './functionCompletion';
import { joinOnAt, onConditions, relatedTables } from './joinCompletion';
import { AskAgain, routineKey, wantsRoutine } from './routineParams';
import { callAt, entriesFor, paramsOf, parseArgs, signatureView, type Candidate, type ParamInfo } from './signatureHelp';
import { maskSql, sourcesInMasked, statementAt, type NameNode, type SlotOptions } from './sqlCompletion';
import { expandStarMasked, withStarActions } from './starExpansion';

/** What the editor tells the smarter completion. */
export interface SmartEditor {
  /** A SQL or CQL editor (not q, DAX, GraphQL, JSON or commands). */
  sql: () => boolean;
  /** CQL: no table aliases. */
  cql: () => boolean;
  readOnly: () => boolean;
  dialect: () => string;
  /** A name as the dialect reads it: bare or quoted (sqlIdent.writeIdent). */
  ident: () => (name: string) => string;
  /** The names tree completion uses. */
  tree: () => NameNode;
  /** CodeEditor's `tables` and `routines` (undefined: none for this editor). */
  tables: () => TableMeta[] | undefined;
  routines: () => Record<string, RoutineSignature[]> | undefined;
  functions: () => FunctionInfo[] | null | undefined;
  /** "Agregar alias automáticamente". */
  aliasOn: () => boolean;
  t: (key: string, options?: Record<string, unknown>) => string;
  needSchema: () => void;
  needRoutine: (schema: string, name: string, kind: FunctionKind) => void;
  needColumns: (path: string[]) => void;
}

/** How far back the clause before the caret is read. */
const LOOK_BACK = 2000;
/** Past this size the signature tooltip isn't recomputed on each move. */
const SIGNATURE_MAX = 500_000;
/** A column-list item shows at most this much of its columns. */
const LABEL_MAX = 60;

export function smartCompletion(ed: SmartEditor) {
  // -- the masked document, once per document and dialect ---------------------------------------
  const maskedMemo = new WeakMap<Text, { dialect: string; masked: string }>();
  const maskedOf = (doc: Text): string => {
    const dialect = ed.dialect();
    const hit = maskedMemo.get(doc);
    if (hit && hit.dialect === dialect) return hit.masked;
    const masked = maskSql(doc.toString(), dialect);
    maskedMemo.set(doc, { dialect, masked });
    return masked;
  };
  /** The masked statement text from LOOK_BACK before `pos` up to it. */
  const clauseBefore = (masked: string, pos: number) => masked.slice(Math.max(statementAt(masked, pos).from, pos - LOOK_BACK), pos);

  // -- the table metadata, indexed once per `tables` array ----------------------------------------
  let indexOf: { tables: TableMeta[]; index: MetaIndex } | null = null;
  const index = (tables: TableMeta[]): MetaIndex => {
    if (indexOf?.tables !== tables) indexOf = { tables, index: metaIndex(tables) };
    return indexOf.index;
  };

  // -- what is asked of the host, once each --------------------------------------------------------
  /** Where the caret was when something was asked for: the list reopens
   *  there when it arrives. */
  let reopenAt: number | null = null;
  /** A Tab on a star whose columns weren't loaded: expanded when they are. */
  let pendingStar: number | null = null;
  let schemaAskedFor: TableMeta[] | null = null;
  const schemaAsked = new AskAgain();
  /** Ask for the database's keys, once per `tables` array (again after
   *  RETRY_MS while the same array stays: the read failed); true when asked
   *  now. */
  const askSchema = (pos: number): boolean => {
    const tables = ed.tables();
    if (!tables) return false;
    if (schemaAskedFor !== tables) {
      schemaAskedFor = tables;
      schemaAsked.clear();
    }
    if (!schemaAsked.now('schema', Date.now())) return false;
    reopenAt = pos;
    queueMicrotask(ed.needSchema);
    return true;
  };
  let routinesSeen: object | undefined;
  const routinesAsked = new AskAgain();
  /** Ask for a routine's parameters, once per key and `routines` record
   *  (again after RETRY_MS while the record stays: the read failed). */
  const askRoutine = (f: FunctionInfo) => {
    const routines = ed.routines();
    if (routines === undefined || !wantsRoutine(f)) return;
    if (routinesSeen !== routines) {
      routinesSeen = routines;
      routinesAsked.clear();
    }
    const k = routineKey(f.schema, f.name, f.kind);
    if (routines[k] || !routinesAsked.now(k, Date.now())) return;
    queueMicrotask(() => ed.needRoutine(f.schema, f.name, f.kind));
  };
  let columnsTree: NameNode | null = null;
  const columnsAsked = new Set<string>();
  const askColumns = (paths: string[][], pos: number) => {
    const tree = ed.tree();
    if (columnsTree !== tree) {
      columnsTree = tree;
      columnsAsked.clear();
    }
    for (const p of paths) {
      const k = p.join('\u0000');
      if (columnsAsked.has(k)) continue;
      columnsAsked.add(k);
      reopenAt = pos;
      queueMicrotask(() => ed.needColumns(p));
    }
  };

  // -- `*` expansion -------------------------------------------------------------------------------
  const expandAt = (state: EditorState, pos: number) => expandStarMasked(maskedOf(state.doc), pos, ed.tree(), ed.ident());

  /** Tab on a `*` or `t.*` of a select list: the columns in its place. */
  function expandStarKey(v: EditorView): boolean {
    if (ed.readOnly() || !ed.sql()) return false;
    const sel = v.state.selection.main;
    if (!sel.empty || (v.state.sliceDoc(sel.head - 1, sel.head) !== '*' && v.state.sliceDoc(sel.head, sel.head + 1) !== '*')) return false;
    const r = expandAt(v.state, sel.head);
    if (!r) return false;
    if ('needColumns' in r) {
      askColumns(r.needColumns, sel.head);
      pendingStar = sel.head;
      return true;
    }
    v.dispatch({ changes: r, selection: { anchor: r.from + r.insert.length }, userEvent: 'input.complete', scrollIntoView: true });
    return true;
  }

  /** ⌃Space on a star: "Expandir columnas". */
  const starSource = (ctx: CompletionContext): CompletionResult | null => {
    if (!ctx.explicit || ed.readOnly() || !ed.sql()) return null;
    const r = expandAt(ctx.state, ctx.pos);
    if (!r) return null;
    if ('needColumns' in r) {
      askColumns(r.needColumns, ctx.pos);
      return null;
    }
    const option: Completion = {
      label: ed.t('editor:star.expand'), type: 'text', boost: 99,
      apply: (view, completion) => view.dispatch({
        changes: r, selection: { anchor: r.from + r.insert.length }, annotations: pickedCompletion.of(completion), userEvent: 'input.complete',
      }),
    };
    return { from: ctx.pos, options: [option], filter: false };
  };

  /** The `select-star` warnings with the expansion as their quick fix. */
  function lint(view: EditorView, diags: Diagnostic[]): Diagnostic[] {
    if (!ed.sql() || ed.readOnly() || !diags.some((d) => d.source === 'select-star')) return diags;
    return withStarActions(diags, (pos) => {
      const r = expandAt(view.state, pos);
      return r && 'insert' in r ? r : null;
    }, ed.t('editor:star.expand'));
  }

  // -- JOIN … ON, aliases, related tables ------------------------------------------------------------
  const alias = autoAlias(() => !ed.cql() && ed.aliasOn());
  /** What name completion adds at a table position (`pos`: the caret). */
  function slotOptions(pos: number): SlotOptions {
    const tables = ed.tables();
    return {
      alias,
      ident: ed.ident(),
      joinTables: tables
        ? (sources) => {
          askSchema(pos);
          return relatedTables(sources, index(tables), (name) => ed.t('editor:join.related', { table: name }));
        }
        : undefined,
    };
  }

  const conditionsAt = (state: EditorState, pos: number, from: number) => {
    const tables = ed.tables();
    if (!tables) return null;
    const masked = maskedOf(state.doc);
    const on = joinOnAt(clauseBefore(masked, from));
    if (!on) return null;
    askSchema(pos);
    return onConditions(on, sourcesInMasked(masked, from, ed.tree()), index(tables), ed.ident(), (fk, joined) =>
      ed.t('editor:join.fk', { table: fk.outgoing ? fk.other.name : joined.name }));
  };

  /** After `JOIN t [alias] ON`: the whole condition of each foreign key. */
  const joinOnSource = (ctx: CompletionContext): CompletionResult | null => {
    if (!ed.sql()) return null;
    const word = ctx.matchBefore(/[\w$#]*/) ?? { from: ctx.pos, text: '' };
    if (!word.text && !ctx.explicit) return null;
    const options = conditionsAt(ctx.state, ctx.pos, word.from);
    return options?.length ? { from: word.from, options, validFor: /^[\w$#]*$/ } : null;
  };

  // -- INSERT and UPDATE column lists -----------------------------------------------------------------
  const columnListSource = (ctx: CompletionContext): CompletionResult | null => {
    const tables = ed.tables();
    if (!tables || ed.readOnly() || !ed.sql()) return null;
    const word = ctx.matchBefore(/[\w$#]*/) ?? { from: ctx.pos, text: '' };
    if (!word.text && !ctx.explicit) return null;
    const slot = columnListAt(clauseBefore(maskedOf(ctx.state.doc), word.from));
    if (!slot) return null;
    askSchema(ctx.pos);
    const meta = index(tables).table(slot.table);
    if (!meta?.columns.length) {
      askColumns([slot.table], ctx.pos);
      return null;
    }
    const cols = writableColumns(meta);
    if (!cols.length) return null;
    const ident = ed.ident();
    const names = cols.map((c) => ident(c.name));
    const insert = slot.kind === 'insert';
    const label = insert ? `(${names.join(', ')}) VALUES (…)` : names.map((n) => `${n} = …`).join(', ');
    const option: Completion = {
      label, type: 'snippet', boost: 99,
      detail: ed.t(insert ? 'editor:columnList.insert' : 'editor:columnList.update'),
      apply: snippet(insert ? insertSnippet(cols, ident) : updateSnippet(cols, ident)),
      ...(label.length > LABEL_MAX ? { displayLabel: `${label.slice(0, LABEL_MAX)}…` } : {}),
    };
    return { from: word.from, options: [option] };
  };

  /** A blank just typed opens the list here: a column list, or JOIN
   *  conditions to offer. */
  function opensList(state: EditorState, pos: number): boolean {
    if (!ed.sql() || !ed.tables()) return false;
    if (columnListAt(clauseBefore(maskedOf(state.doc), pos))) return true;
    return (conditionsAt(state, pos, pos)?.length ?? 0) > 0;
  }

  // -- procedures and signatures ------------------------------------------------------------------
  /** A routine's parameters: its own signature once read, else the
   *  catalog's `args` read as parameters. */
  const paramsFor = (f: FunctionInfo): ParamInfo[] | null => {
    const sigs = ed.routines()?.[routineKey(f.schema, f.name, f.kind)];
    if (sigs?.length) return paramsOf(sigs[0]);
    askRoutine(f);
    return parseArgs(f.args);
  };

  /** After EXEC or CALL: the procedures, inserted with their parameters. */
  function procedures(ctx: CompletionContext, functionIndex: FunctionIndex): CompletionResult | null {
    return ed.sql() ? procedureCompletion(ctx, functionIndex, ed.dialect(), paramsFor) : null;
  }

  const refreshSignatures = StateEffect.define<null>();

  function signatureTooltip(state: EditorState): Tooltip | null {
    if (!ed.sql()) return null;
    const list = ed.functions();
    const sel = state.selection.main;
    if (!list?.length || !sel.empty || state.doc.length > SIGNATURE_MAX) return null;
    const site = callAt(maskedOf(state.doc), sel.head);
    if (!site) return null;
    const entries = entriesFor(list, site.path);
    if (!entries.length) return null;
    const routines = ed.routines();
    const candidates: Candidate[] = [];
    const read = new Set<string>();
    for (const f of entries) {
      const k = routineKey(f.schema, f.name, f.kind);
      const sigs = routines?.[k];
      if (sigs?.length) {
        // One read gives every overload of the routine.
        if (!read.has(k)) for (const s of sigs) candidates.push({ params: paramsOf(s), args: '', returns: s.returns || f.returns });
        read.add(k);
        continue;
      }
      askRoutine(f);
      candidates.push({ params: parseArgs(f.args), args: f.args, returns: f.returns });
    }
    const shown = signatureView(site.path.join('.'), candidates, site, (n) => ed.t('editor:functionOverloads', { count: n }));
    // At the call's `(` when it's on the caret's line, else at the caret.
    const pos = state.doc.lineAt(site.open).number === state.doc.lineAt(sel.head).number ? site.open : sel.head;
    return {
      pos, above: true, strictSide: false, arrow: false,
      create: () => {
        const dom = document.createElement('div');
        dom.className = 'cm-sig-help';
        if (shown.active) {
          const b = document.createElement('b');
          b.className = 'cm-sig-active';
          b.textContent = shown.text.slice(...shown.active);
          dom.append(shown.text.slice(0, shown.active[0]), b, shown.text.slice(shown.active[1]));
        } else dom.textContent = shown.text;
        return { dom };
      },
    };
  }

  const signatureField = StateField.define<Tooltip | null>({
    create: signatureTooltip,
    update: (v, tr) => (tr.docChanged || tr.selection || tr.effects.some((e) => e.is(refreshSignatures)) ? signatureTooltip(tr.state) : v),
    provide: (f) => showTooltip.from(f),
  });

  const extension: Extension = [
    signatureField,
    EditorView.theme({
      // Clicks go through it to the text it covers.
      '.cm-sig-help': { padding: '2px 8px', fontSize: '12px', fontFamily: 'var(--nm-mono)', color: 'var(--nm-text-dim)', pointerEvents: 'none' },
      '.cm-sig-active': { color: 'var(--nm-text-strong)', fontWeight: '700' },
    }),
  ];

  /** `tables` or `routines` changed: the tooltip follows, and the list
   *  reopens where it asked for them if the caret stayed. */
  function changed(view: EditorView) {
    view.dispatch({ effects: refreshSignatures.of(null) });
    const sel = view.state.selection.main;
    const at = reopenAt;
    if (at !== null && view.hasFocus && sel.empty && sel.head === at) {
      reopenAt = null;
      startCompletion(view);
    }
  }

  /** New names (columns arrived): a Tab that waited for them expands now. */
  function namesChanged(view: EditorView) {
    const at = pendingStar;
    const sel = view.state.selection.main;
    if (at === null || !sel.empty || sel.head !== at) return;
    pendingStar = null;
    expandStarKey(view);
  }

  return {
    extension, slotOptions, expandStarKey, lint, procedures, opensList, changed, namesChanged,
    sources: [starSource, joinOnSource, columnListSource],
  };
}
