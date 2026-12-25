<script lang="ts">
import type { EditorView as View } from '@codemirror/view';
import { Vim } from '@replit/codemirror-vim';

// Shared by every editor: Vim's `:w` (defined once, for all of them) saves
// the editor it was typed in, and the editor that had the focus last runs
// the editor commands the palette asks for.
const saveOf = new WeakMap<View, () => void>();
Vim.defineEx('write', 'w', (cm) => saveOf.get(cm.cm6 as View)?.());
let lastClaim: (() => void) | null = null;
</script>

<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from 'vue';
import { EditorState, Compartment, Prec, StateEffect, StateField, countColumn, type Extension, type Range } from '@codemirror/state';
import {
  Decoration, EditorView, WidgetType, hoverTooltip, keymap, placeholder as cmPlaceholder, repositionTooltips, showTooltip, tooltips,
  type DecorationSet, type Tooltip, type TooltipView,
} from '@codemirror/view';
import { basicSetup } from 'codemirror';
import {
  CompletionContext, closeCompletion, snippet, snippetCompletion, startCompletion, type Completion, type CompletionResult,
} from '@codemirror/autocomplete';
import { indentWithTab, redo, selectAll, toggleComment, undo } from '@codemirror/commands';
import { vim } from '@replit/codemirror-vim';
import { gotoLine, openSearchPanel } from '@codemirror/search';
import {
  PostgreSQL, MySQL, MariaSQL, MSSQL, SQLite, StandardSQL, PLSQL, Cassandra, type SQLDialect,
  keywordCompletionSource,
} from '@codemirror/lang-sql';
import { json } from '@codemirror/lang-json';
import { qCompletion, qLanguage, qPath } from '../composables/qLanguage';
import { daxCompletion, daxInName, daxLanguage, type DaxOther } from '../composables/daxLanguage';
import { graphqlCompletion, graphqlLanguage } from '../composables/graphqlLanguage';
import { editorTheme } from '../composables/editorTheme';
import { editorFontSize, resolvedTheme } from '../composables/appearance';
import { forEachDiagnostic, forceLinting, linter, lintGutter, setDiagnostics, type Diagnostic } from '@codemirror/lint';
import type { FunctionInfo, FunctionKind, Language, RoutineSignature } from '../api/types';
import { useTranslation } from 'i18next-vue';
import { SLASH_COMMANDS, slashRun, slashTyping, type SlashId } from '../composables/slashCommands';
import ContextMenu, { type MenuItem } from './ContextMenu.vue';
import { wrapSelection, type Snippet } from '../composables/snippets';
import { inStringOrComment, pasteRange, shouldFormatPaste } from '../composables/pasteFormat';
import { insertColumnAt } from '../composables/insertColumns';
import {
  fileCompletion, isTableSlot, nameCompletion, nameTree, quotePath, readerPathAt, readerSnippet, tableSlotAt,
  type NameNode,
} from '../composables/sqlCompletion';
import { commandNameCompletion } from '../composables/commandCompletion';
import { consoleNameCompletion } from '../composables/consoleCompletion';
import { collectionCompletion, cypherNameCompletion, fluxNameCompletion, functionCompletion, functionFlavor, functionIndex, offersAny, withoutFunctionNames, type FunctionIndex } from '../composables/functionCompletion';
import { VIM_SETTING, bindingLabel, commandDef, commandForEvent, defaultBinding, freedDefault, keyOfEvent, recordingKeys, registerCommand, runCommand } from '../composables/commands';
import { useSettingsStore } from '../stores/settings';
import type { HoverItem, TableHoverState, TableHoverTarget } from '../composables/tableHover';
import type { RunLens } from '../composables/resultNames';
import { acceptAll as acceptProposal, cancelProposal, proposalExtension, propose, type ProposalEnd } from '../composables/editorProposal';
import { spotRange } from '../composables/findPreview';
import type { TableMeta } from '../composables/completionMeta';
import { AUTO_ALIAS_SETTING } from '../composables/autoAlias';
import { smartCompletion } from '../composables/smartCompletion';
import { quoteIdent, writeIdent } from '../composables/sqlIdent';

// CodeMirror 6 wrapped for DBine: the language comes from the driver
// (`language` + `dialect`), `schema` feeds table/column completion and
// `functions` the engine's functions (composables/functionCompletion.ts).
// ⌘↵ runs the selection (or everything), ⌘⇧↵ the statement at the cursor,
// ⌘L shows the estimated plan, ⌘⇧L runs with the actual plan, ⌘S saves.
// Those keys come from the action registry (composables/commands.ts), so the
// user can change them; the editor runs its own commands (`editor` scope)
// before CodeMirror and Vim see the key.
//
// "Modo Vim en el editor" (setting `editor.vim`) turns Vim keys on in every
// editor at once; its status line shows the mode and takes `:` commands, and
// `:w` saves as ⌘S does.

const props = withDefaults(defineProps<{
  modelValue: string;
  language?: Language;
  dialect?: string;
  /** The driver (DriverInfo.id): with `dialect`, how the engine reads bare
   *  names, where engines share a dialect (composables/sqlIdent.ts). */
  driverId?: string;
  readOnly?: boolean;
  /** table → columns, for completion; `schema.table` keys put the table
   *  under its schema. */
  schema?: Record<string, string[]>;
  /** The connection's other databases, for completion after `db.`, each
   *  like `schema` (null: not loaded yet); only on engines whose queries
   *  read them (`cross_database`). */
  databases?: Record<string, Record<string, string[]> | null>;
  /** The database's object names by kind (the driver's object kinds:
   *  `key`, `index`, `collection`, `label`…), for the languages whose slots
   *  take a given kind (a command console's key or store, Cypher's labels
   *  and relationship types). */
  objectNames?: Record<string, string[]>;
  /** The connection's database names, for the HTTP consoles whose request
   *  names one (CouchDB's `POST /db/_find`). */
  databaseNames?: string[];
  /** InfluxDB: each bucket's measurements' field keys (their columns typed
   *  `field`), for Flux's `r._field == "`; a measurement not there isn't
   *  loaded. */
  fieldNames?: Record<string, Record<string, string[]>>;
  /** The tab's database (InfluxDB's bucket), whose names `schema` holds. */
  database?: string;
  placeholder?: string;
  /** "Calidad de código": the problems of a text (QueryView asks the
   *  backend). Null: no marks. */
  lint?: ((doc: string) => Promise<Diagnostic[]>) | null;
  /** The right-click menu offers running, the plans and formatting (the
   *  parent handles `run`, `runStatement`, `plan` and `format`). */
  runActions?: boolean;
  /** More entries for the right-click menu, after the editor's own. */
  menuItems?: (() => MenuItem[]) | null;
  /** Snippets: abbreviation + Tab expands them; also offered by completion. */
  snippets?: Snippet[];
  /** The name at a position that ⌘/Ctrl+click opens (underlined while the
   *  key is down), or null. The parent handles `navigate`. */
  linkAt?: ((doc: string, pos: number) => { from: number; to: number } | null) | null;
  /** A "DataFrame SQL" cell: DuckDB's file readers in table
   *  positions, and inside their quotes "Elegir archivo…" (`pickFile`) and
   *  `grantedFiles` (composables/sqlCompletion.ts). */
  fileReaders?: boolean;
  grantedFiles?: string[];
  /** The native file dialog: the chosen path, or null. */
  pickFile?: (() => Promise<string | null>) | null;
  /** A notebook's parameters: completion offers them as `{{name}}`
   *  (after `{{`, or with ⌃Space outside strings and comments). */
  params?: { name: string; detail?: string }[];
  /** The table named at a position, whose columns a popup shows when the
   *  pointer rests on it (composables/tableHover.ts), or null. */
  tableHover?: ((doc: string, pos: number) => TableHoverTarget | null) | null;
  /** Names completion offers besides the tables in `schema` (KDB+'s
   *  functions and variables; a Power BI model's measures, with their home
   *  table as `parent`), each with its object kind. */
  otherNames?: DaxOther[];
  /** The engine's function catalog (`Session::function_catalog`) for
   *  completion. Null: not loaded yet, asked for with `needFunctions` on
   *  focus and on completion; absent: none for this editor. */
  functions?: FunctionInfo[] | null;
  /** "▶ Ejecutar" above each statement's first line (with its name, if a
   *  comment gives it one); the parent handles `lens`. Null: none. */
  lenses?: RunLens[] | null;
  /** The lens offers "Plan" too (engines with execution plans). */
  lensPlan?: boolean;
  /** A run is going on: the lenses show dimmed and do nothing. */
  lensBusy?: boolean;
  /** Format on paste: turns pasted multi-line text into formatted text
   *  (composables/pasteFormat.ts says which pastes). Null: plain pastes. */
  pasteFormat?: ((text: string) => Promise<string>) | null;
  /** Table metadata (composables/completionMeta.ts): column flags and
   *  foreign keys, for `*` expansion's neighbours, JOIN conditions and
   *  column lists. Absent: none for this editor. */
  tables?: TableMeta[];
  /** Routine signatures read so far, by routineKey(schema, name, kind). Absent:
   *  this editor asks for none. */
  routines?: Record<string, RoutineSignature[]>;
  /** "Verificar sintaxis": ⌘⇧K and the menu item ask the parent
   *  (`checkSyntax`). Without it, ⌘⇧K stays CodeMirror's "delete line". */
  syntaxCheck?: boolean;
  /** The "/" commands (composables/slashCommands.ts): `/` and a letter at the
   *  start of an empty line opens their menu, ⌘K anywhere. The parent
   *  handles `slash`. Off in the consoles where a line may start with `/`. */
  slashCommands?: boolean;
  /** "Ejecutar paso a paso" (composables/stepRun.ts): its keys and the menu
   *  item ask the parent (`runSteps`). */
  stepRun?: boolean;
  /** The statement a step-by-step run is at: highlighted and scrolled into
   *  view. Null: none. */
  stepAt?: { from: number; to: number } | null;
}>(), {
  language: 'sql', dialect: '', driverId: '', readOnly: false, schema: () => ({}), databases: undefined, databaseNames: () => [], fieldNames: () => ({}), database: '', objectNames: () => ({}), placeholder: '', lint: null, runActions: false, menuItems: null, snippets: () => [], linkAt: null,
  fileReaders: false, grantedFiles: () => [], pickFile: null, params: () => [], tableHover: null, otherNames: () => [],
  lenses: null, lensPlan: false, lensBusy: false, functions: undefined, pasteFormat: null, tables: undefined, routines: undefined, syntaxCheck: false, slashCommands: false,
  stepRun: false, stepAt: null,
});

const emit = defineEmits<{
  'update:modelValue': [value: string];
  /** ⌘↵: the selection (or everything); `from`: where it starts in the text. */
  run: [text: string, from: number];
  /** The selection changed what ⌘↵ runs (a range picked, changed or cleared). */
  runnableChange: [];
  /** ⌘⇧↵: the statement at the cursor (`cursor`, an index into `doc`). */
  runStatement: [doc: string, cursor: number];
  /** ⌘⌥↵ (with `stepRun`): the selection (or everything) one statement at a time; `from`: where it starts. */
  runSteps: [text: string, from: number];
  /** ⌘L: estimated plan. ⌘⇧L: run with the actual plan. */
  plan: [text: string, actual: boolean, from: number];
  save: [];
  /** A "/" command was picked (or typed and sent with Enter); its line is gone
   *  from the text. `arg`: the request after `/ai`. */
  slash: [id: SlashId, arg: string];
  /** ⇧⌥F: format the code. */
  format: [];
  /** ⌘⇧K (with `syntaxCheck`): the selection (or everything) for the
   *  server's parser; `from`: where it starts in the text. */
  checkSyntax: [text: string, from: number];
  /** Completion reached a table whose columns aren't loaded: `[schema, table]`
   *  or `[table]`, in `database` when it's another one. The list reopens
   *  when `schema` (or `databases`) brings them. */
  needColumns: [path: string[], database?: string];
  /** Completion reached `db.` and that database's objects aren't loaded. */
  needDatabase: [database: string];
  /** Completion is on a bare name the user is typing (two characters or
   *  more): the names holding it can be searched on the server (the store
   *  knows only part of a big database). The list reopens when `schema`
   *  brings them. */
  needPrefix: [prefix: string];
  /** Completion was asked for while `schema` is empty. The list reopens
   *  when `schema` brings names. */
  needNames: [];
  /** A proposed edit ended: every change decided, the text edited (`stale`) or dropped. */
  proposalEnd: [why: ProposalEnd];
  /** The editor took the focus, or completion was asked for, while
   *  `functions` is null. The list reopens when they arrive. */
  needFunctions: [];
  /** ⌘/Ctrl+click on a name `linkAt` knows. */
  navigate: [doc: string, pos: number];
  /** A lens was clicked: `lineFrom` is the start of its statement's line;
   *  `plan`: its "Plan" (the estimated plan). */
  lens: [lineFrom: number, plan: boolean];
  /** A foreign-key or column-list feature was reached: read the database's
   *  keys for `tables` (the host reads them once). */
  needSchema: [];
  /** Signature help or EXEC/CALL reached a routine whose parameters
   *  aren't in `routines`. */
  needRoutine: [schema: string, name: string, kind: FunctionKind];
}>();

const host = ref<HTMLDivElement | null>(null);
let view: EditorView | null = null;
const lang = new Compartment();
const ro = new Compartment();
const ph = new Compartment();
const lintC = new Compartment();
const vimC = new Compartment();

// -- Vim mode --------------------------------------------------------------------------------
const settings = useSettingsStore();
const vimOn = () => settings.get<boolean>(VIM_SETTING, false) === true;
/** The status line (mode, pending keys, the `:` prompt): small and quiet. */
const vimTheme = EditorView.theme({
  '.cm-panels-bottom': { borderTop: '1px solid var(--nm-border)' },
  '.cm-vim-panel': {
    padding: '1px 10px', minHeight: '18px', fontFamily: 'var(--nm-mono)', fontSize: '11px', lineHeight: '18px',
    color: 'var(--nm-text-dim)', display: 'flex', alignItems: 'center',
  },
  '.cm-vim-panel input': { fontFamily: 'var(--nm-mono)', fontSize: '12px', color: 'var(--nm-text-strong)' },
});
function vimExt(): Extension {
  return vimOn() ? [vim({ status: true }), vimTheme] : [];
}

/** Gutter marks and squiggles, a moment after typing stops. */
function lintExt(): Extension {
  const source = props.lint;
  return source ? [linter(async (v) => smart.lint(v, await source(v.state.doc.toString())), { delay: 600 }), lintGutter()] : [];
}

const DIALECTS: Record<string, SQLDialect> = {
  postgres: PostgreSQL, mysql: MySQL, mariadb: MariaSQL, mssql: MSSQL, sybase: MSSQL,
  sqlite: SQLite, oracle: PLSQL, cql: Cassandra,
};

/** Schemas, tables and columns, with what comes after a dot resolved by
 *  name (`sales.`, `orders.`, an alias). A table whose columns aren't loaded
 *  yet asks for them, and the list reopens when they arrive; so does a list
 *  asked for before there are any names at all. */
/** The dialect names are written in (composables/sqlIdent.ts): the
 *  driver's, 'cql' in a CQL editor. */
const identDialect = () => (props.language === 'cql' ? 'cql' : props.dialect);
/** A name in the dialect's quotes, the quote inside escaped. */
const quoteName = (label: string) => quoteIdent(label, identDialect());

function nameSource(dialect: SQLDialect) {
  const quote = quoteName;

  return (ctx: CompletionContext): CompletionResult | null => {
    const { result, needNames, needColumns, columnsIn, needDatabase } = nameCompletion(ctx, names().tree, quote, props.dialect, smart.slotOptions(ctx.pos));
    const n = names();
    if (needNames && !n.namesAsked) {
      // No names yet (the tab's connection isn't open): ask once; the list
      // opens when they arrive if the cursor stayed.
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    const asked = needColumns && [columnsIn ?? '', ...needColumns].join('\u0000');
    if (needColumns && asked && !n.asked.has(asked)) {
      n.asked.add(asked);
      reopenAt = ctx.pos;
      emit('needColumns', needColumns, columnsIn);
    }
    if (needDatabase !== undefined && !n.asked.has(`\u0001${needDatabase}`)) {
      n.asked.add(`\u0001${needDatabase}`);
      reopenAt = ctx.pos;
      emit('needDatabase', needDatabase);
    }
    // A bare name being typed (not after a dot): its matches on the server.
    const word = ctx.matchBefore(/[\w$#]{2,}$/);
    if (word && ctx.state.sliceDoc(Math.max(0, word.from - 1), word.from) !== '.') {
      const asked = `\u0002${word.text.toLowerCase()}`;
      if (!n.asked.has(asked)) {
        n.asked.add(asked);
        reopenAt = ctx.pos;
        emit('needPrefix', word.text);
      }
    }
    return result;
  };
}

/** The tree of `schema`, built once per `schema` object. The completion
 *  sources read it when asked instead of being rebuilt with it: a new
 *  `schema` (a notebook's context recomputed, columns arriving) must not
 *  reconfigure the language, since CodeMirror then drops the open list and
 *  asks the new sources again as if nobody had asked (the list after
 *  FROM, opened by itself, closed at once). */
let namesOf: {
  schema: Record<string, string[]>;
  databases: Record<string, Record<string, string[]> | null> | undefined;
  tree: NameNode;
  asked: Set<string>;
  namesAsked: boolean;
} | null = null;
function names() {
  if (namesOf?.schema !== props.schema || namesOf.databases !== props.databases) {
    namesOf = {
      schema: props.schema,
      databases: props.databases,
      tree: nameTree(props.schema, props.databases),
      asked: new Set(),
      namesAsked: false,
    };
  }
  return namesOf;
}

// -- the smarter SQL completion (composables/smartCompletion.ts) -------------------------------
const smart = smartCompletion({
  sql: () => (props.language === 'sql' || props.language === 'cql') && props.dialect !== 'q',
  cql: () => props.language === 'cql',
  readOnly: () => props.readOnly,
  dialect: () => props.dialect,
  ident: () => (name: string) => writeIdent(name, identDialect(), props.driverId),
  tree: () => names().tree,
  tables: () => props.tables,
  routines: () => props.routines,
  functions: () => props.functions,
  aliasOn: () => settings.get<boolean>(AUTO_ALIAS_SETTING, true) !== false,
  t: (key, options) => t(key, options ?? {}),
  needSchema: () => emit('needSchema'),
  needRoutine: (schema, name, kind) => emit('needRoutine', schema, name, kind),
  needColumns: (path) => emit('needColumns', path),
});

// -- DuckDB's file readers ("DataFrame SQL" cells) ------------------------------------------
/** A reader: the snippet `read_csv('|')`, then the list inside the quotes. */
function readerOption(name: string, format: string): Completion {
  const insert = snippet(readerSnippet(name));
  return {
    label: name, type: 'function', detail: format, boost: -1,
    apply: (v, c, from, to) => {
      insert(v, c, from, to);
      // Not from inside the pick's own transaction.
      setTimeout(() => startCompletion(v));
    },
  };
}

/** "Elegir archivo…": the native dialog, and its path between the quotes. */
function pickOption(at: { from: number; to: number }): Completion {
  return {
    label: t('editor:pickFile'), type: 'file', boost: 99,
    apply: (v) => {
      const pick = props.pickFile;
      if (!pick) return;
      void pick().then((path) => {
        if (!path || !view) return;
        // Where the quotes are now (the text may have moved meanwhile).
        const now = readerPathAt(new CompletionContext(v.state, v.state.selection.main.head, true)) ?? at;
        const insert = quotePath(path);
        const after = v.state.sliceDoc(now.to, now.to + 2);
        const end = now.from + insert.length + (after.startsWith("')") ? 2 : after.startsWith("'") ? 1 : 0);
        v.dispatch({ changes: { from: now.from, to: now.to, insert }, selection: { anchor: end }, userEvent: 'input.complete' });
        v.focus();
      });
    },
  };
}
const fileSource = (ctx: CompletionContext): CompletionResult | null =>
  fileCompletion(ctx, { enabled: props.fileReaders, grantedFiles: props.grantedFiles, pick: props.pickFile ? pickOption : null }, readerOption);

/** Where the cursor was when a table's columns were asked for. */
let reopenAt: number | null = null;

// -- the engine's functions (composables/functionCompletion.ts) -----------------------------
/** The index of `functions`, built once per catalog. */
let functionsOf: { list: readonly FunctionInfo[]; dotted: boolean; index: FunctionIndex } | null = null;
function functionIndexNow(): FunctionIndex | null {
  const list = props.functions;
  if (!list) return null;
  // DAX's dots are part of a function's name (INFO.VIEW.TABLES).
  const dotted = props.language === 'dax';
  if (functionsOf?.list !== list || functionsOf.dotted !== dotted) {
    functionsOf = { list, dotted, index: functionIndex(list, (n) => t('editor:functionOverloads', { count: n }), dotted) };
  }
  return functionsOf.index;
}
/** Where the cursor was when completion found the catalog not loaded yet. */
let functionsReopenAt: number | null = null;
/** The catalog isn't loaded: ask the host for it (it loads it once). */
function askFunctions() {
  if (props.functions !== null || props.readOnly) return;
  if (!functionFlavor(props.language, props.dialect) && props.dialect !== 'q' && props.language !== 'graphql') return;
  emit('needFunctions');
}
/** What the functions offer at a position, once per state: the keywords
 *  ask too, to leave out those a function stands for. */
const functionsMemo = new WeakMap<EditorState, { pos: number; explicit: boolean; result: CompletionResult | null }>();
function functionsAt(ctx: CompletionContext): CompletionResult | null {
  const flavor = functionFlavor(props.language, props.dialect);
  if (!flavor || props.readOnly) return null;
  const index = functionIndexNow();
  if (!index) {
    if (props.functions === null && (ctx.explicit || ctx.matchBefore(/[\w$]$/))) functionsReopenAt = ctx.pos;
    askFunctions();
    return null;
  }
  // An engine without a catalog (or nothing this language takes): no reading at all.
  if (!offersAny(index, flavor)) return null;
  const memo = functionsMemo.get(ctx.state);
  if (memo && memo.pos === ctx.pos && memo.explicit === ctx.explicit) return memo.result;
  const result = (flavor === 'sql' ? smart.procedures(ctx, index) : null) ?? functionCompletion(ctx, index, flavor, props.dialect);
  functionsMemo.set(ctx.state, { pos: ctx.pos, explicit: ctx.explicit, result });
  return result;
}

/** The SQL language with DBine's name completion, and keywords kept out of
 *  the list where a table name goes (or after a dot), so the names aren't
 *  buried under them. Keywords rank below names and functions, and those
 *  that name a function the list offers (MySQL's `LEFT`) are left out. */
function sqlLanguage(dialect: SQLDialect): Extension {
  const keywords = keywordCompletionSource(dialect, true, (label, type) => ({ label, type, boost: -2 }));
  const afterDot = (ctx: CompletionContext) => {
    const word = ctx.matchBefore(/[\w$#]*/);
    return /\.\s*$/.test(ctx.state.sliceDoc(Math.max(0, (word?.from ?? ctx.pos) - 2), word?.from ?? ctx.pos));
  };
  return [
    dialect.language,
    dialect.language.data.of({ autocomplete: nameSource(dialect) }),
    dialect.language.data.of({ autocomplete: fileSource }),
    ...smart.sources.map((source) => dialect.language.data.of({ autocomplete: source })),
    dialect.language.data.of({
      autocomplete: (ctx: CompletionContext) => {
        if (tableSlotAt(ctx) || afterDot(ctx)) return null;
        const r = keywords(ctx);
        return r && !(r instanceof Promise) ? withoutFunctionNames(r, functionsAt(ctx)) : r;
      },
    }),
  ];
}

/** KDB+'s q (dialect `q`, whatever the language says): its tokenizer, and
 *  completion of q's words, the connection's names and the columns of the
 *  tables the statement names (composables/qLanguage.ts). */
function qExtension(): Extension {
  const source = (ctx: CompletionContext): CompletionResult | null => {
    if (inStringOrComment(ctx.state, ctx.pos)) return null;
    const n = names();
    const { result, needColumns } = qCompletion(ctx, { tables: props.schema, others: props.otherNames, functions: props.functions });
    if (props.functions === null) {
      if (result) functionsReopenAt = ctx.pos;
      askFunctions();
    }
    if (!Object.keys(props.schema).length && !props.otherNames.length && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    for (const t of needColumns) {
      if (n.asked.has(t)) continue;
      n.asked.add(t);
      reopenAt = ctx.pos;
      // `.ns.t` is `t` of the namespace (schema) `.ns`.
      emit('needColumns', qPath(t));
    }
    return result;
  };
  return [qLanguage, qLanguage.data.of({ autocomplete: source })];
}

/** DAX (Power BI): its tokenizer, and completion of the model's tables,
 *  columns, measures and the query's own names (composables/daxLanguage.ts);
 *  the functions come from the catalog (`functionsAt`, the `dax` flavor). */
function daxExtension(): Extension {
  const source = (ctx: CompletionContext): CompletionResult | null => {
    const n = names();
    const { result, needColumns } = daxCompletion(ctx, { tables: props.schema, others: props.otherNames, functions: props.functions });
    if ((result || ctx.explicit) && !Object.keys(props.schema).length && !props.otherNames.length && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    for (const table of needColumns) {
      if (n.asked.has(table)) continue;
      n.asked.add(table);
      reopenAt = ctx.pos;
      emit('needColumns', [table]);
    }
    return result;
  };
  return [daxLanguage, daxLanguage.data.of({ autocomplete: source })];
}

/** GraphQL with REST requests (Weaviate): its tokenizer, and completion of
 *  the collections, their properties and Weaviate's arguments, keys and
 *  operators, filtered by the function catalog (composables/graphqlLanguage.ts). */
function graphqlExtension(): Extension {
  const source = (ctx: CompletionContext): CompletionResult | null => {
    const n = names();
    const { result, needColumns } = graphqlCompletion(ctx, { tables: props.schema, functions: props.functions });
    if (props.functions === null) {
      if (result) functionsReopenAt = ctx.pos;
      askFunctions();
    }
    if ((result || ctx.explicit) && !Object.keys(props.schema).length && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    for (const table of needColumns) {
      if (n.asked.has(table)) continue;
      n.asked.add(table);
      reopenAt = ctx.pos;
      emit('needColumns', [table]);
    }
    return result;
  };
  return [graphqlLanguage, graphqlLanguage.data.of({ autocomplete: source })];
}

/** JSON (the MongoDB shell, the other document engines): the catalog's
 *  operators and methods come from `functionsAt`; after `db.`, the
 *  database's collections (functionCompletion.collectionCompletion). The
 *  store knows only the collections loaded so far: reaching `db.` asks for
 *  them (`needPrefix`, opening the connection first with `needNames`), and
 *  the list opens again when they arrive if the cursor stayed. The HTTP
 *  consoles (Elasticsearch, Solr, Qdrant, Milvus, Pinecone, Chroma, CouchDB,
 *  and Faiss's commands)
 *  get the index, collection or database where their request names one
 *  (composables/consoleCompletion.ts), asked for the same way. */
function jsonExtension(): Extension {
  const support = json();
  const source = (ctx: CompletionContext): CompletionResult | null => {
    const objects = Object.keys(props.schema);
    const request = consoleNameCompletion(ctx, props.driverId, { objects, databases: props.databaseNames });
    const result = request ?? collectionCompletion(ctx, objects);
    if (!result) return null;
    const n = names();
    if (!result.options.length && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    // The connection's databases are all known once it's open: nothing to search.
    if (request?.names === 'databases') return result.options.length ? result : null;
    const typed = ctx.state.sliceDoc(result.from, ctx.pos);
    const asked = `\u0002${typed.toLowerCase()}`;
    if (!n.asked.has(asked)) {
      n.asked.add(asked);
      reopenAt = ctx.pos;
      emit('needPrefix', typed);
    }
    return result.options.length ? result : null;
  };
  return [support, support.language.data.of({ autocomplete: source })];
}

/** Cypher (Neo4j, HelixDB): the graph's labels, relationship types and
 *  properties where a pattern or an expression takes them
 *  (functionCompletion.cypherNameCompletion); the functions come from the
 *  catalog (`functionsAt`). Names not loaded yet are asked for like SQL's
 *  (`needNames`, `needPrefix`, `needColumns`), and the list opens again when
 *  they arrive if the cursor stayed. */
function cypherExtension(): Extension {
  const source = (ctx: CompletionContext): CompletionResult | null => {
    const n = names();
    const { result, needColumns, needNames } = cypherNameCompletion(ctx, {
      labels: props.objectNames.label ?? [],
      // Neo4j's `relationship` kind, HelixDB's `edge`.
      relationships: [...(props.objectNames.relationship ?? []), ...(props.objectNames.edge ?? [])],
      properties: (name) => (props.schema[name]?.length ? props.schema[name] : undefined),
    });
    if (!result) return null;
    if (needNames && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    if (needColumns) {
      if (!n.asked.has(needColumns)) {
        n.asked.add(needColumns);
        reopenAt = ctx.pos;
        emit('needColumns', [needColumns]);
      }
    } else if (!result.options.some((o) => o.type === 'property')) {
      // A label or type being typed: the ones holding it on the server.
      const typed = ctx.state.sliceDoc(result.from, ctx.pos);
      const asked = `\u0002${typed.toLowerCase()}`;
      if (!n.asked.has(asked)) {
        n.asked.add(asked);
        reopenAt = ctx.pos;
        emit('needPrefix', typed);
      }
    }
    return result.options.length ? result : null;
  };
  return EditorState.languageData.of(() => [{ autocomplete: source }]);
}

/** Command consoles (Redis, Valkey, Dragonfly, etcd, Ahnlich): the keys,
 *  search indexes or stores where the command's syntax in the catalog
 *  takes one (composables/commandCompletion.ts); the commands themselves
 *  come from `functionsAt`. The explorer knows only part of a big keyspace:
 *  the names holding what's typed are asked of the server (`needPrefix`,
 *  opening the connection first with `needNames`), and the list opens
 *  again when they arrive if the cursor stayed. */
function commandExtension(): Extension {
  const source = (ctx: CompletionContext): CompletionResult | null => {
    // The arguments' syntax is the catalog's: read it first, and the list
    // opens again when it arrives if the cursor stayed.
    if (props.functions === null) {
      functionsReopenAt = ctx.pos;
      askFunctions();
      return null;
    }
    const byKind = props.objectNames;
    const result = commandNameCompletion(ctx, props.functions, {
      key: byKind.key ?? [],
      index: byKind.index ?? [],
      // Ahnlich's stores are its `collection` objects.
      store: byKind.collection ?? [],
    });
    if (!result) return null;
    const n = names();
    if (!result.options.length && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    const typed = ctx.state.sliceDoc(result.from, ctx.pos);
    const asked = `\u0002${typed.toLowerCase()}`;
    if (!n.asked.has(asked)) {
      n.asked.add(asked);
      reopenAt = ctx.pos;
      emit('needPrefix', typed);
    }
    return result.options.length ? result : null;
  };
  return EditorState.languageData.of(() => [{ autocomplete: source }]);
}

/** Flux (InfluxDB 2): the buckets, measurements and fields inside the
 *  strings that name them (functionCompletion.fluxNameCompletion); the
 *  functions come from the catalog (`functionsAt`). Names not loaded yet
 *  are asked for (`needNames`, `needPrefix`, `needColumns`), and the list
 *  opens again when they arrive if the cursor stayed. */
function fluxExtension(): Extension {
  const source = (ctx: CompletionContext): CompletionResult | null => {
    const tab = props.database;
    const { result, kind, bucket, needColumns, needDatabase, needNames } = fluxNameCompletion(ctx, {
      buckets: props.databaseNames,
      bucket: tab,
      measurements: (b) => {
        if (b === tab) return Object.keys(props.schema);
        const other = props.databases?.[b];
        // A bucket the connection doesn't list: nothing to offer or ask.
        if (other === undefined) return [];
        return other ? Object.keys(other) : undefined;
      },
      fields: (b, m) => props.fieldNames[b]?.[m],
    });
    if (!result) return null;
    const n = names();
    if (needNames && !n.namesAsked) {
      n.namesAsked = true;
      reopenAt = ctx.pos;
      emit('needNames');
    }
    if (needDatabase !== undefined && !n.asked.has(`\u0001${needDatabase}`)) {
      n.asked.add(`\u0001${needDatabase}`);
      reopenAt = ctx.pos;
      emit('needDatabase', needDatabase);
    }
    const asked = needColumns && `${bucket}\u0000${needColumns}`;
    if (needColumns && asked && !n.asked.has(asked)) {
      n.asked.add(asked);
      reopenAt = ctx.pos;
      emit('needColumns', [needColumns], bucket === tab ? undefined : bucket);
    }
    if (kind === 'measurement' && bucket === tab) {
      // The tab's bucket may hold more measurements than the explorer loaded.
      const typed = ctx.state.sliceDoc(result.from, ctx.pos);
      const prefix = `\u0002${typed.toLowerCase()}`;
      if (!n.asked.has(prefix)) {
        n.asked.add(prefix);
        reopenAt = ctx.pos;
        emit('needPrefix', typed);
      }
    }
    return result.options.length ? result : null;
  };
  return EditorState.languageData.of(() => [{ autocomplete: source }]);
}

function languageExt(): Extension {
  if (props.dialect === 'q') return qExtension();
  switch (props.language) {
    case 'dax': return daxExtension();
    case 'graphql': return graphqlExtension();
    case 'json': return jsonExtension();
    case 'cypher': return cypherExtension();
    case 'redis': return commandExtension();
    case 'flux': return fluxExtension();
    case 'cql': return sqlLanguage(Cassandra);
    case 'sql': return sqlLanguage(DIALECTS[props.dialect] ?? StandardSQL);
    default: return [];
  }
}

/** Typing the space after FROM/JOIN opens the table list without ⌃Space. */
const openTableList = EditorView.updateListener.of((u) => {
  if (!u.docChanged || !u.transactions.some((tr) => tr.isUserEvent('input.type'))) return;
  if (props.language !== 'sql' && props.language !== 'cql') return;
  if (!Object.keys(props.schema).length && !props.fileReaders) return;
  const pos = u.state.selection.main.head;
  // Only right after the space (or comma) typed: not while typing a name.
  if (!/[\s,]$/.test(u.state.sliceDoc(pos - 1, pos))) return;
  // Not from inside this update: the editor refuses a dispatch mid-update.
  if (isTableSlot(u.state.sliceDoc(Math.max(0, pos - 2000), pos)) || smart.opensList(u.state, pos)) queueMicrotask(() => startCompletion(u.view));
});

// -- snippets ----------------------------------------------------------------------------------
/** The word before the cursor, when it can be an abbreviation (not after a
 *  dot or inside a longer name). */
function abbreviationBefore(state: EditorState, pos: number): { from: number; text: string } | null {
  const line = state.doc.lineAt(pos);
  const m = /[\w]+$/.exec(state.sliceDoc(line.from, pos));
  if (!m) return null;
  const from = pos - m[0].length;
  if (from > line.from && /[.\w$#@:]/.test(state.sliceDoc(from - 1, from))) return null;
  return { from, text: m[0] };
}

/** Where no snippet or parameter goes: a string, a comment, and DAX's
 *  'table names' and [column or measure] references (`[ca‸` is a name). */
function noSnippetAt(state: EditorState, pos: number): boolean {
  return inStringOrComment(state, pos) || daxInName(state, pos);
}

/** Tab after an abbreviation: the snippet replaces it, with its tab stops. */
function expandSnippet(v: EditorView): boolean {
  if (props.readOnly || !props.snippets.length) return false;
  const sel = v.state.selection.main;
  if (!sel.empty || noSnippetAt(v.state, sel.head)) return false;
  const word = abbreviationBefore(v.state, sel.head);
  if (!word) return false;
  const s = props.snippets.find((x) => x.abbr === word.text) ?? props.snippets.find((x) => x.abbr.toLowerCase() === word.text.toLowerCase());
  if (!s) return false;
  closeCompletion(v);
  snippet(s.body)(v, null, word.from, sel.head);
  return true;
}

/** A wrapping snippet (`nofmt`) around the selection, as one undoable
 *  change; the selected text stays byte for byte. */
function wrapWith(v: EditorView, s: Snippet): void {
  const r = v.state.selection.main;
  const insert = wrapSelection(s.body, v.state.sliceDoc(r.from, r.to));
  v.dispatch({ changes: { from: r.from, to: r.to, insert }, selection: { anchor: r.from + insert.length }, userEvent: 'input.complete', scrollIntoView: true });
}

/** The "/" commands' menu: only for `/` plus a letter alone on a line (⌘K
 *  also for a lone `/`); picking one removes its line and tells the parent. */
const slashSource = (ctx: CompletionContext): CompletionResult | null => {
  if (!props.slashCommands || props.readOnly) return null;
  const line = ctx.state.doc.lineAt(ctx.pos);
  const typing = slashTyping(ctx.state.sliceDoc(line.from, ctx.pos), ctx.explicit);
  if (!typing) return null;
  return {
    from: line.from + typing.from,
    options: SLASH_COMMANDS.map((c, i) => ({
      label: `/${c.id}`,
      detail: t(`editor:slash.${c.id}`),
      type: 'keyword',
      boost: 100 - i,
      apply: (v: EditorView, _c: Completion, from: number, to: number) => {
        if (c.arg) {
          // The request follows: `/ai ` and the cursor after it.
          v.dispatch({ changes: { from, to, insert: `/${c.id} ` }, selection: { anchor: from + c.id.length + 2 }, userEvent: 'input.complete' });
          return;
        }
        runSlash(v, c.id, '');
      },
    })),
    validFor: /^\/[a-z]*$/,
  };
};

/** Take the command's line out of the text and hand the command over. */
function runSlash(v: EditorView, id: SlashId, arg: string) {
  const line = v.state.doc.lineAt(v.state.selection.main.head);
  v.dispatch({ changes: { from: line.from, to: line.to, insert: '' }, selection: { anchor: line.from }, userEvent: 'delete' });
  emit('slash', id, arg);
}

/** Enter at the end of `/ai <request>` (or another command's line, when the
 *  menu isn't open): runs it. Anything else is a normal Enter. */
function enterSlash(v: EditorView): boolean {
  if (!props.slashCommands || props.readOnly) return false;
  const sel = v.state.selection.main;
  const line = v.state.doc.lineAt(sel.head);
  if (!sel.empty || sel.head !== line.to) return false;
  const cmd = slashRun(line.text);
  if (!cmd) return false;
  runSlash(v, cmd.id, cmd.arg);
  return true;
}

/** ⌘K: open the menu on an empty line (a new one under a line with text). */
function openSlashMenu(v: EditorView) {
  if (!props.slashCommands || props.readOnly) return;
  const line = v.state.doc.lineAt(v.state.selection.main.head);
  if (line.text.trim()) {
    v.dispatch({ changes: { from: line.to, insert: '\n/' }, selection: { anchor: line.to + 2 }, userEvent: 'input' });
  } else {
    v.dispatch({ changes: { from: line.from, to: line.to, insert: '/' }, selection: { anchor: line.from + 1 }, userEvent: 'input' });
  }
  startCompletion(v);
}

/** The snippets as completion entries too (any language: not tied to one). */
const snippetSource = (ctx: CompletionContext): CompletionResult | null => {
  if (!props.snippets.length || props.readOnly) return null;
  // With a selection, ⌃Space offers the snippets that wrap it.
  if (!ctx.state.selection.main.empty) {
    if (!ctx.explicit) return null;
    const wraps = props.snippets.filter((s) => s.wrap);
    if (!wraps.length) return null;
    return { from: ctx.pos, options: wraps.map((s) => ({ label: s.abbr, detail: s.detail, type: 'snippet', boost: 50, apply: (v: EditorView) => wrapWith(v, s) })) };
  }
  if (noSnippetAt(ctx.state, ctx.pos)) return null;
  const word = abbreviationBefore(ctx.state, ctx.pos);
  // Not after a dot (`sales.`, `sales.or`): a name goes there, not a snippet,
  // even when the list was opened explicitly.
  if (!word && (!ctx.explicit || /[.\w$#@:]$/.test(ctx.state.sliceDoc(Math.max(0, ctx.pos - 1), ctx.pos)))) return null;
  return {
    from: word?.from ?? ctx.pos,
    options: props.snippets.map((s) => snippetCompletion(s.body, { label: s.abbr, detail: s.detail, type: 'snippet', boost: -1 })),
    validFor: /^\w*$/,
  };
};

/** A notebook's parameters as `{{name}}`: after a typed `{{` (the closing
 *  braces the editor added are replaced too), or on ⌃Space in code. */
const paramSource = (ctx: CompletionContext): CompletionResult | null => {
  // Never inside a string, a comment or a DAX name: a parameter there doesn't run.
  if (!props.params.length || props.readOnly || noSnippetAt(ctx.state, ctx.pos)) return null;
  const typed = ctx.matchBefore(/\{\{[ \t]*\w*$/);
  if (!typed && !ctx.explicit) return null;
  const word = typed ?? ctx.matchBefore(/\w*$/);
  const from = word?.from ?? ctx.pos;
  const closing = ctx.state.sliceDoc(ctx.pos, ctx.pos + 2);
  const to = typed && closing === '}}' ? ctx.pos + 2 : typed && closing.startsWith('}') ? ctx.pos + 1 : ctx.pos;
  return {
    from,
    to,
    options: props.params.map((p) => ({ label: `{{${p.name}}}`, apply: `{{${p.name}}}`, detail: p.detail, type: 'variable', boost: typed ? 99 : 1 })),
    validFor: typed ? /^\{\{[ \t]*\w*$/ : /^\w*$/,
  };
};

// -- ⌘/Ctrl+click on a name ---------------------------------------------------------------------
const setLink = StateEffect.define<{ from: number; to: number } | null>();
const linkMark = Decoration.mark({ class: 'cm-dbine-link' });
const linkField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(deco, tr) {
    for (const e of tr.effects) if (e.is(setLink)) return e.value ? Decoration.set([linkMark.range(e.value.from, e.value.to)]) : Decoration.none;
    return tr.docChanged ? Decoration.none : deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});
const linkKey = (e: MouseEvent | KeyboardEvent) => (navigator.platform.toLowerCase().includes('mac') ? e.metaKey : e.ctrlKey);
let linkShown: { from: number; to: number } | null = null;
function showLink(v: EditorView, r: { from: number; to: number } | null) {
  if (r?.from === linkShown?.from && r?.to === linkShown?.to) return;
  linkShown = r;
  v.dispatch({ effects: setLink.of(r) });
}
// "Which column is this value?": with the cursor on a value of an INSERT's
// VALUES, a tooltip names its column and the column list highlights it
// (composables/insertColumns.ts). Without a list, the table's columns from
// `schema`, in order.
const insertMark = Decoration.mark({ class: 'cm-insert-col' });
/** Past this size, recomputing on each cursor move isn't worth it. */
const INSERT_HINT_MAX = 500_000;
function columnsOf(table: string): string[] | null {
  const want = table.toLowerCase();
  const last = want.split('.').pop()!;
  const entries = Object.entries(props.schema);
  return entries.find(([k]) => k.toLowerCase() === want)?.[1]
    ?? entries.find(([k]) => k.toLowerCase().split('.').pop() === last)?.[1]
    ?? null;
}
interface InsertHint { tooltip: Tooltip | null; deco: DecorationSet }
const noHint: InsertHint = { tooltip: null, deco: Decoration.none };
function insertHint(state: EditorState): InsertHint {
  const sel = state.selection.main;
  if (!sel.empty || state.doc.length > INSERT_HINT_MAX) return noHint;
  const r = insertColumnAt(state.doc.toString(), sel.head, props.language, props.dialect, columnsOf);
  if (!r) return noHint;
  const text = r.name
    ? t('editor:insertColumn', { name: r.name, n: r.index + 1, total: r.total })
    : t('editor:insertExtra', { n: r.index + 1, total: r.total });
  const tooltip: Tooltip = {
    pos: sel.head, above: true, strictSide: false, arrow: false,
    create: () => {
      const dom = document.createElement('div');
      dom.className = 'cm-insert-col-tip';
      dom.textContent = text;
      return { dom };
    },
  };
  const deco = r.from !== null && r.to !== null && r.to > r.from ? Decoration.set([insertMark.range(r.from, r.to)]) : Decoration.none;
  return { tooltip, deco };
}
const insertHints = StateField.define<InsertHint>({
  create: insertHint,
  update: (v, tr) => (tr.docChanged || tr.selection ? insertHint(tr.state) : v),
  provide: (f) => [showTooltip.from(f, (v) => v.tooltip), EditorView.decorations.from(f, (v) => v.deco)],
});
const insertTheme = EditorView.theme({
  '.cm-insert-col': { backgroundColor: 'color-mix(in srgb, var(--nm-accent) 28%, transparent)', borderRadius: '2px' },
  // Clicks go through it to the text it covers (the line above the cursor).
  '.cm-insert-col-tip': { padding: '2px 8px', fontSize: '12px', fontFamily: 'var(--nm-mono)', color: 'var(--nm-text)', pointerEvents: 'none' },
});

const links = [
  linkField,
  EditorView.domEventHandlers({
    mousemove(e, v) {
      if (!props.linkAt || !linkKey(e)) { if (linkShown) showLink(v, null); return false; }
      const pos = v.posAtCoords({ x: e.clientX, y: e.clientY });
      showLink(v, pos === null ? null : props.linkAt(v.state.doc.toString(), pos));
      return false;
    },
    mousedown(e, v) {
      if (!props.linkAt || e.button !== 0 || !linkKey(e)) return false;
      const pos = v.posAtCoords({ x: e.clientX, y: e.clientY });
      if (pos === null || !props.linkAt(v.state.doc.toString(), pos)) return false;
      e.preventDefault();
      showLink(v, null);
      emit('navigate', v.state.doc.toString(), pos);
      return true;
    },
    keyup(_e, v) { if (linkShown) showLink(v, null); return false; },
    mouseleave(_e, v) { if (linkShown) showLink(v, null); return false; },
  }),
  EditorView.baseTheme({
    '.cm-dbine-link': { textDecoration: 'underline', cursor: 'pointer', color: 'var(--nm-syn-link)' },
    '.cm-completionIcon-snippet:after': { content: "'⧉'" },
    '.cm-completionIcon-file:after': { content: "'⋯'" },
  }),
];

// -- a table's columns on hover -------------------------------------------------------------
/** The popup's body for a state: loading, the columns, nothing known, or the error. */
function fillTableHover(body: HTMLElement, s: TableHoverState) {
  body.replaceChildren();
  const note = (text: string, cls = '') => {
    const p = document.createElement('div');
    p.className = `cm-table-hover-note ${cls}`;
    p.textContent = text;
    body.append(p);
  };
  if (s.status === 'loading') return note(t('editor:tableHover.loading'));
  if (s.status === 'empty') return note(t('editor:tableHover.empty'));
  if (s.status === 'error') return note(t('editor:tableHover.error', { error: s.message, interpolation: { escapeValue: false } }), 'is-error');
  if (s.status === 'unknown') return note(t('editor:tableHover.unknown'));
  if (s.status === 'item') return fillHoverItem(body, s.item, note);
  if (s.comment) note(s.comment, 'is-comment');
  const table = document.createElement('table');
  for (const c of s.columns) {
    const tr = table.insertRow();
    const name = tr.insertCell();
    name.className = 'cm-table-hover-name';
    name.textContent = c.name;
    if (c.primary_key) {
      const pk = document.createElement('span');
      pk.className = 'cm-table-hover-pk';
      pk.textContent = 'PK';
      pk.title = t('editor:tableHover.primaryKey');
      name.append(' ', pk);
    }
    const type = tr.insertCell();
    type.className = 'cm-table-hover-type';
    type.textContent = c.data_type;
    const nul = tr.insertCell();
    nul.className = 'cm-table-hover-null';
    // SQL's own words: not translated.
    nul.textContent = c.nullable === null ? '' : c.nullable ? 'NULL' : 'NOT NULL';
    const comment = tr.insertCell();
    comment.className = 'cm-table-hover-comment';
    comment.textContent = c.comment ?? '';
  }
  body.append(table);
}

/** A DAX [column] or [measure]: what it is, its type (and key or format),
 *  its description and a measure's expression. */
function fillHoverItem(body: HTMLElement, it: HoverItem, note: (text: string, cls?: string) => void) {
  const span = (cls: string, text: string) => {
    const e = document.createElement('span');
    e.className = cls;
    e.textContent = text;
    return e;
  };
  const head = document.createElement('div');
  head.className = 'cm-table-hover-note cm-table-hover-kind';
  head.append(span('', t(`editor:tableHover.kind.${it.kind}`)));
  if (it.data_type) head.append(' · ', span('cm-table-hover-type', it.data_type));
  if (it.primary_key) {
    const pk = span('cm-table-hover-pk', 'PK');
    pk.title = t('editor:tableHover.primaryKey');
    head.append(' ', pk);
  }
  if (it.format) head.append(' · ', t('editor:tableHover.format'), ' ', span('cm-table-hover-type', it.format));
  body.append(head);
  if (it.comment) note(it.comment, 'is-comment');
  if (it.expression) {
    const pre = document.createElement('pre');
    pre.className = 'cm-table-hover-expr';
    pre.textContent = it.expression;
    body.append(pre);
  }
  if (it.loading) note(t('editor:tableHover.loadingDefinition'));
  else if (it.error) note(t('editor:tableHover.definitionError', { error: it.error, interpolation: { escapeValue: false } }), 'is-error');
  else if (it.hidden) note(t('editor:tableHover.noExpression'));
}

function tableHoverView(v: EditorView, target: TableHoverTarget): TooltipView {
  const dom = document.createElement('div');
  dom.className = 'cm-table-hover';
  const title = document.createElement('div');
  title.className = 'cm-table-hover-title';
  title.textContent = target.title;
  const body = document.createElement('div');
  body.className = 'cm-table-hover-body';
  dom.append(title, body);
  let mounted = false;
  const stop = target.watch((s) => {
    // A DAX reference's own `'Table'[name]`, once known.
    title.textContent = s.status === 'item' ? s.item.title : target.title;
    fillTableHover(body, s);
    // A new size: placed again (not from inside the editor's own update).
    if (mounted) requestAnimationFrame(() => repositionTooltips(v));
  });
  mounted = true;
  return { dom, destroy: stop };
}

/** After the pointer rests ~400 ms on a table's name; it stays open while
 *  the pointer is over it and closes when it leaves or the text changes. */
const tableHoverExt = [
  hoverTooltip((v, pos, side) => {
    const source = props.tableHover;
    if (!source) return null;
    const target = source(v.state.doc.toString(), pos);
    if (!target) return null;
    // At a word's edge, only when the pointer is on the word's side.
    if ((pos === target.from && side < 0) || (pos === target.to && side > 0)) return null;
    return { pos: target.from, end: target.to, above: false, create: (view) => tableHoverView(view, target) };
  }, { hoverTime: 400, hideOnChange: true }),
  EditorView.baseTheme({
    '.cm-tooltip.cm-tooltip-hover:has(.cm-table-hover)': { padding: 0 },
    '.cm-table-hover': {
      maxWidth: 'min(640px, 90vw)', maxHeight: '320px', overflow: 'auto', fontSize: '12px', color: 'var(--nm-text)', backgroundColor: 'inherit',
    },
    '.cm-table-hover-title': {
      position: 'sticky', top: 0, left: 0, padding: '4px 8px', fontFamily: 'var(--nm-mono)', fontWeight: '600',
      color: 'var(--nm-text-strong)', borderBottom: '1px solid var(--nm-border)', backgroundColor: 'inherit',
    },
    '.cm-table-hover-body': { padding: '4px 0' },
    '.cm-table-hover-note': { padding: '2px 8px', color: 'var(--nm-text-dim)', whiteSpace: 'normal', maxWidth: '460px' },
    '.cm-table-hover-note.is-error': { color: 'var(--nm-error-fg)' },
    '.cm-table-hover-note.is-comment': { fontStyle: 'italic', paddingBottom: '4px' },
    '.cm-table-hover table': { borderCollapse: 'collapse' },
    '.cm-table-hover td': { padding: '1px 8px', verticalAlign: 'top', whiteSpace: 'nowrap' },
    '.cm-table-hover-name': { fontFamily: 'var(--nm-mono)', color: 'var(--nm-text-strong)' },
    '.cm-table-hover-type': { fontFamily: 'var(--nm-mono)', color: 'var(--nm-syn-type)' },
    '.cm-table-hover-null': { fontFamily: 'var(--nm-mono)', fontSize: '11px', color: 'var(--nm-text-muted)' },
    '.cm-table-hover td.cm-table-hover-comment': { color: 'var(--nm-text-dim)', whiteSpace: 'normal', minWidth: '120px', maxWidth: '280px' },
    '.cm-table-hover-note.cm-table-hover-kind': { color: 'var(--nm-text)' },
    '.cm-table-hover-expr': {
      margin: '2px 0 0', padding: '4px 8px', fontFamily: 'var(--nm-mono)', fontSize: '12px', whiteSpace: 'pre', color: 'var(--nm-text)',
      borderTop: '1px solid var(--nm-border)',
    },
    '.cm-table-hover-pk': {
      fontSize: '10px', padding: '0 3px', borderRadius: '3px', color: 'var(--nm-warn-fg)', border: '1px solid currentColor',
    },
  }),
];

// -- the run lens: "▶ Ejecutar · Plan  name" above each statement --------------------------
// A dim row over the statement's first line, as code lenses are: a block
// widget of a fixed height, so lines don't jump. QueryView feeds the
// statements (the engine's own split, a moment after typing stops); until
// new ones arrive, the old ones move with the text.
const LENS_HEIGHT = 18;
class LensWidget extends WidgetType {
  constructor(readonly name: string | null, readonly indent: number, readonly plan: boolean) { super(); }
  eq(o: LensWidget) { return o.name === this.name && o.indent === this.indent && o.plan === this.plan; }
  get estimatedHeight() { return LENS_HEIGHT; }
  toDOM(v: EditorView) {
    const dom = document.createElement('div');
    dom.className = 'cm-run-lens';
    dom.setAttribute('aria-hidden', 'true');
    dom.style.paddingLeft = `calc(6px + ${this.indent}ch)`;
    const action = (label: string, title: string, plan: boolean) => {
      const a = document.createElement('span');
      a.className = 'cm-run-lens-action';
      a.textContent = label;
      a.title = title;
      // The editor keeps its focus and cursor.
      a.addEventListener('mousedown', (e) => e.preventDefault());
      a.addEventListener('click', (e) => {
        e.preventDefault();
        if (!props.lensBusy) emit('lens', v.posAtDOM(dom), plan);
      });
      return a;
    };
    dom.append(action(`▶ ${t('editor:lens.run')}`, t('editor:lens.runTip'), false));
    if (this.plan) {
      const sep = document.createElement('span');
      sep.className = 'cm-run-lens-sep';
      sep.textContent = '|';
      dom.append(sep, action(t('editor:lens.plan'), t('editor:lens.planTip'), true));
    }
    if (this.name) {
      const n = document.createElement('span');
      n.className = 'cm-run-lens-name';
      n.textContent = this.name;
      n.title = this.name;
      dom.append(n);
    }
    return dom;
  }
}
interface LensConfig { lenses: RunLens[]; plan: boolean }
const setLenses = StateEffect.define<LensConfig>();
function lensDecos(state: EditorState, c: LensConfig): DecorationSet {
  const out: Range<Decoration>[] = [];
  let last = -1;
  for (const l of c.lenses) {
    if (l.start < 0 || l.start > state.doc.length) continue;
    const line = state.doc.lineAt(l.start);
    // One per line: two statements on a line share the first's.
    if (line.number === last) continue;
    last = line.number;
    const indent = countColumn(/^\s*/.exec(line.text)![0], state.tabSize);
    out.push(Decoration.widget({ widget: new LensWidget(l.name, indent, c.plan), block: true, side: -1 }).range(line.from));
  }
  return Decoration.set(out, true);
}
const lensField = StateField.define<DecorationSet>({
  create: (state) => (props.lenses?.length ? lensDecos(state, { lenses: props.lenses, plan: props.lensPlan }) : Decoration.none),
  update(deco, tr) {
    for (const e of tr.effects) if (e.is(setLenses)) return e.value.lenses.length ? lensDecos(tr.state, e.value) : Decoration.none;
    return tr.docChanged ? deco.map(tr.changes) : deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});
const lensExt = [
  lensField,
  EditorView.baseTheme({
    '.cm-run-lens': {
      display: 'flex', alignItems: 'center', height: `${LENS_HEIGHT}px`, overflow: 'hidden', whiteSpace: 'nowrap',
      fontFamily: 'var(--nm-font)', fontSize: '11px', lineHeight: `${LENS_HEIGHT}px`, color: 'var(--nm-text-muted)', userSelect: 'none',
    },
    '.cm-run-lens-action': { cursor: 'pointer', flexShrink: 0 },
    '.cm-run-lens-action:hover': { color: 'var(--ide-focus, var(--nm-primary))', textDecoration: 'underline' },
    '.cm-run-lens-sep': { margin: '0 6px', opacity: 0.6, flexShrink: 0 },
    '.cm-run-lens-name': { marginLeft: '12px', minWidth: 0, overflow: 'hidden', textOverflow: 'ellipsis', fontStyle: 'italic', color: 'var(--nm-text-dim)' },
  }),
];

// -- "Ejecutar paso a paso": the statement it is at, highlighted (`stepAt`) ---------------------
const setStep = StateEffect.define<{ from: number; to: number } | null>();
const stepLine = Decoration.line({ class: 'cm-step-line' });
function stepDecos(state: EditorState, at: { from: number; to: number } | null): DecorationSet {
  if (!at || at.from < 0 || at.to > state.doc.length || at.to < at.from) return Decoration.none;
  const out: Range<Decoration>[] = [];
  const last = state.doc.lineAt(at.to).number;
  for (let n = state.doc.lineAt(at.from).number; n <= last; n++) out.push(stepLine.range(state.doc.line(n).from));
  return Decoration.set(out);
}
const stepField = StateField.define<DecorationSet>({
  create: (state) => stepDecos(state, props.stepAt),
  update(deco, tr) {
    for (const e of tr.effects) if (e.is(setStep)) return stepDecos(tr.state, e.value);
    return tr.docChanged ? deco.map(tr.changes) : deco;
  },
  provide: (f) => EditorView.decorations.from(f),
});
const stepExt = [
  stepField,
  EditorView.baseTheme({
    '.cm-step-line': { backgroundColor: 'color-mix(in srgb, var(--ide-focus, #007fd4) 14%, transparent)', boxShadow: 'inset 3px 0 0 var(--ide-focus, #007fd4)' },
  }),
];

/** The selection, or the whole text when nothing is selected. */
function runnableText(v: EditorView): string {
  return runnable(v).text;
}

/** The selected range ('' when empty), to tell when what ⌘↵ runs changed. */
let runRange = '';

/** The selection (or the whole text) and where it starts in the document. */
function runnable(v: EditorView): { text: string; from: number } {
  const sel = v.state.selection.main;
  return sel.empty ? { text: v.state.doc.toString(), from: 0 } : { text: v.state.sliceDoc(sel.from, sel.to), from: sel.from };
}

onMounted(() => {
  view = new EditorView({
    parent: host.value!,
    state: EditorState.create({
      doc: props.modelValue,
      extensions: [
        // Before the keymaps: Vim sees the keys first (its own `Esc`, `j`…).
        vimC.of(vimExt()),
        // Enter runs a typed `/ai …` line; the open menu's Enter (picking) wins over it.
        Prec.high(keymap.of([{ key: 'Enter', run: enterSlash }])),
        keymap.of([
          { key: 'Tab', run: expandSnippet },
          { key: 'Tab', run: (v) => smart.expandStarKey(v) },
          indentWithTab,
        ]),
        basicSetup,
        // Completions and hints live in <body>, not inside the editor's
        // box: there they open upwards when the cursor is on the last
        // lines, instead of being cut off or hidden under the results.
        tooltips({ parent: document.body }),
        themeC.of(editorTheme(resolvedTheme.value)),
        lang.of(languageExt()),
        ro.of(EditorState.readOnly.of(props.readOnly)),
        ph.of(cmPlaceholder(props.placeholder)),
        lintC.of(lintExt()),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) emit('update:modelValue', u.state.doc.toString());
          if (u.selectionSet) {
            const sel = u.state.selection.main;
            const range = sel.empty ? '' : `${sel.from}:${sel.to}`;
            if (range !== runRange) {
              runRange = range;
              emit('runnableChange');
            }
          }
        }),
        openTableList,
        EditorState.languageData.of(() => [{ autocomplete: slashSource }, { autocomplete: snippetSource }, { autocomplete: paramSource }, { autocomplete: functionsAt }]),
        EditorView.domEventHandlers({ paste: onPasteEvent }),
        links,
        insertHints,
        insertTheme,
        smart.extension,
        tableHoverExt,
        lensExt,
        stepExt,
        proposalExtension((why) => emit('proposalEnd', why)),
      ],
    }),
  });
  saveOf.set(view, () => emit('save'));
  host.value!.addEventListener('keydown', onKeyCapture, true);
  host.value!.addEventListener('keydown', onKeyBubble);
  host.value!.addEventListener('focusin', claimCommands);
  host.value!.addEventListener('focusin', askFunctions);
});

onBeforeUnmount(() => {
  releaseCommands();
  if (lastClaim === releaseCommands) lastClaim = null;
  view?.destroy();
});

// -- the editor's commands -----------------------------------------------------------------------
/** ⌘⇧K is CodeMirror's "delete line": "Verificar sintaxis" takes it only in
 *  editors that have the check, and gives it back when moved to other keys. */
const CHECK_SYNTAX = 'editor.checkSyntax';
const STEP_RUN = 'editor.runStepByStep';
const runsHere = (id: string) => (id !== CHECK_SYNTAX || props.syntaxCheck) && (id !== 'editor.slashMenu' || props.slashCommands)
  && (id !== STEP_RUN || props.stepRun);
const checkSyntaxDefault = (e: KeyboardEvent) => keyOfEvent(e) === defaultBinding(commandDef(CHECK_SYNTAX)!);

/** What each `editor` command does in this editor. */
const editorCommands: Record<string, (v: EditorView) => void> = {
  'editor.run': (v) => { const r = runnable(v); emit('run', r.text, r.from); },
  'editor.runStatement': (v) => emit('runStatement', v.state.doc.toString(), v.state.selection.main.head),
  [STEP_RUN]: (v) => { const r = runnable(v); emit('runSteps', r.text, r.from); },
  'editor.planEstimated': (v) => { const r = runnable(v); emit('plan', r.text, false, r.from); },
  'editor.planActual': (v) => { const r = runnable(v); emit('plan', r.text, true, r.from); },
  'editor.format': () => emit('format'),
  [CHECK_SYNTAX]: (v) => { const r = runnable(v); emit('checkSyntax', r.text, r.from); },
  'file.save': () => emit('save'),
  'editor.comment': (v) => { if (!props.readOnly) toggleComment(v); },
  'editor.find': (v) => { openSearchPanel(v); },
  'editor.gotoLine': (v) => { gotoLine(v); },
  'editor.autocomplete': (v) => { startCompletion(v); },
  'editor.slashMenu': (v) => openSlashMenu(v),
  'editor.pastePlain': (v) => { void pastePlain(v); },
};

/** Before CodeMirror (and Vim): the registry's editor keys run here, in any
 *  Vim mode. */
function onKeyCapture(e: KeyboardEvent) {
  if (!view || recordingKeys.value) return;
  const id = commandForEvent(e, 'editor');
  const run = id && runsHere(id) ? editorCommands[id] : undefined;
  if (run) {
    e.preventDefault();
    e.stopPropagation();
    run(view);
  } else if (freedDefault(e, 'editor') && !checkSyntaxDefault(e)) {
    // Its action moved to other keys: CodeMirror's own binding stays quiet.
    e.preventDefault();
    e.stopPropagation();
  } else {
    // A window command's keys (⌘I: the AI panel) win over CodeMirror's own
    // binding for them (⌘I selects the enclosing syntax). Run here, so the
    // window's handler and the macOS menu don't run it again.
    const global = commandForEvent(e, 'global');
    if (global && runCommand(global)) {
      e.preventDefault();
      e.stopPropagation();
    }
  }
}

/** In Vim mode, Esc belongs to the editor (back to NORMAL): it doesn't close
 *  the dialog or panel around it. */
function onKeyBubble(e: KeyboardEvent) {
  if (e.key === 'Escape' && vimOn()) e.stopPropagation();
}

/** The palette (and any other caller of `runCommand`) runs the editor
 *  commands on the editor that had the focus last. */
let releases: (() => void)[] = [];
function releaseCommands() {
  releases.forEach((f) => f());
  releases = [];
}
function claimCommands() {
  if (releases.length || !view) return;
  const alive = () => !!view && document.body.contains(view.dom) && view.dom.offsetParent !== null;
  releases = Object.entries(editorCommands).map(([id, run]) => registerCommand(id, () => { if (view) { run(view); view.focus(); } }, () => alive() && runsHere(id)));
  // The newest registration wins: give way when another editor takes the focus.
  lastClaim?.();
  lastClaim = releaseCommands;
}

// Vim on or off, in every editor, as soon as the setting changes.
watch(vimOn, () => view?.dispatch({ effects: vimC.reconfigure(vimExt()) }));

// Theme and font size (Configuración › General) follow at once.
const themeC = new Compartment();
watch(resolvedTheme, (t) => view?.dispatch({ effects: themeC.reconfigure(editorTheme(t)) }));
watch(editorFontSize, () => view?.requestMeasure());

// External changes (another tab loaded the query, a script was inserted).
watch(() => props.modelValue, (v) => {
  if (view && v !== view.state.doc.toString()) {
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: v } });
  }
});
watch(() => [props.language, props.dialect], () => {
  view?.dispatch({ effects: lang.reconfigure(languageExt()) });
});
// New names: the sources read them when asked (names()), nothing to rebuild.
watch(() => [props.schema, props.databases, props.databaseNames, props.objectNames, props.fieldNames], () => {
  if (!view) return;
  // The columns asked for after a dot arrived: show them if the cursor stayed.
  const at = reopenAt;
  reopenAt = null;
  if (at !== null && view.state.selection.main.empty && view.state.selection.main.head === at) startCompletion(view);
  smart.namesChanged(view);
});
// Table metadata or routine signatures arrived: the tooltip and the list follow.
watch(() => [props.tables, props.routines], () => { if (view) smart.changed(view); });
// The catalog arrived: the list opens again if completion asked for it
// where the cursor still is.
watch(() => props.functions, (list) => {
  const at = functionsReopenAt;
  if (!list) return;
  functionsReopenAt = null;
  const sel = view?.state.selection.main;
  if (view?.hasFocus && at !== null && sel?.empty && sel.head === at) startCompletion(view);
});
watch(() => props.readOnly, (r) => view?.dispatch({ effects: ro.reconfigure(EditorState.readOnly.of(r)) }));
// The placeholder follows a language switch.
watch(() => props.placeholder, (p) => view?.dispatch({ effects: ph.reconfigure(cmPlaceholder(p)) }));
// Another connection or other rules: lint again with them.
watch(() => props.lint, () => view?.dispatch({ effects: lintC.reconfigure(lintExt()) }));
// New statements (or none): the lenses follow.
// The step-by-step run moved to another statement: highlight it and show it.
watch(() => props.stepAt, (at) => {
  if (!view) return;
  const ok = at && at.from >= 0 && at.to <= view.state.doc.length;
  view.dispatch({ effects: ok ? [setStep.of(at), EditorView.scrollIntoView(at.from, { y: 'nearest', yMargin: 48 })] : setStep.of(null) });
});
watch(() => [props.lenses, props.lensPlan] as const, ([lenses, plan]) => {
  view?.dispatch({ effects: setLenses.of({ lenses: lenses ?? [], plan }) });
});

// -- right-click menu ------------------------------------------------------------------------
const { t } = useTranslation();
const menu = ref<{ x: number; y: number; items: MenuItem[] } | null>(null);
const isMac = navigator.platform.toLowerCase().includes('mac');
const key = (k: string) => (isMac ? k : k.replace(/⌘/g, 'Ctrl+').replace(/⇧/g, 'Shift+').replace(/⌥/g, 'Alt+'));
/** The keys the user gave the command (they may not be the default). */
const keyOf = (id: string) => bindingLabel(id);

async function copySelection(cut: boolean) {
  if (!view) return;
  const r = view.state.selection.main;
  if (r.empty) return;
  try { await navigator.clipboard.writeText(view.state.sliceDoc(r.from, r.to)); } catch { return; }
  if (cut && !props.readOnly) view.dispatch(view.state.replaceSelection(''));
  view.focus();
}
async function paste() {
  if (!view || props.readOnly) return;
  let text = '';
  try { text = await navigator.clipboard.readText(); } catch { return; }
  if (text) await pasteText(view, text);
  view.focus();
}

/** "Pegar sin formato": the clipboard as copied, whatever format on paste says. */
async function pastePlain(v: EditorView) {
  if (props.readOnly) return;
  let text = '';
  try { text = await navigator.clipboard.readText(); } catch { return; }
  if (text) v.dispatch(v.state.replaceSelection(text), { userEvent: 'input.paste', scrollIntoView: true });
  v.focus();
}

/** A paste, formatted when `pasteFormat` takes it; one transaction either
 *  way, so ⌘Z takes the whole paste back. */
async function pasteText(v: EditorView, text: string): Promise<void> {
  const plain = () => v.dispatch(v.state.replaceSelection(text), { userEvent: 'input.paste', scrollIntoView: true });
  const fmt = props.pasteFormat;
  const range = fmt && shouldFormatPaste(text, props.dialect) ? pasteRange(v.state) : null;
  if (!fmt || !range) return plain();
  const before = v.state.doc;
  let out = text;
  try { out = await fmt(text); } catch { /* a paste never fails: the text as copied */ }
  if (!v.dom.isConnected) return;
  // Edited while it was formatting: the text as copied, where the cursor is now.
  if (v.state.doc !== before) return plain();
  v.dispatch({ changes: { from: range.from, to: range.to, insert: out }, selection: { anchor: range.from + out.length }, userEvent: 'input.paste', scrollIntoView: true });
}

/** ⌘V: CodeMirror's own paste, unless this one is to be formatted. */
function onPasteEvent(e: ClipboardEvent, v: EditorView): boolean {
  if (!props.pasteFormat || props.readOnly) return false;
  const text = e.clipboardData?.getData('text/plain') ?? '';
  if (!shouldFormatPaste(text, props.dialect) || !pasteRange(v.state)) return false;
  e.preventDefault();
  void pasteText(v, text);
  return true;
}
function act(fn: (v: EditorView) => boolean | void) {
  return () => { if (view) { fn(view); view.focus(); } };
}

function openMenu(e: MouseEvent) {
  if (!view) return;
  // Right-click outside the selection moves the cursor there, as editors do.
  const at = view.posAtCoords({ x: e.clientX, y: e.clientY });
  const sel = view.state.selection.main;
  if (at !== null && (sel.empty || at < sel.from || at > sel.to)) view.dispatch({ selection: { anchor: at } });
  const empty = view.state.selection.main.empty;
  const rw = !props.readOnly;
  const items: MenuItem[] = [];
  if (rw) {
    items.push({ label: t('editor:menu.undo'), shortcut: key('⌘Z'), action: act(undo) });
    items.push({ label: t('editor:menu.redo'), shortcut: key('⇧⌘Z'), action: act(redo) });
    items.push({ label: t('editor:menu.cut'), shortcut: key('⌘X'), disabled: empty, divided: true, action: () => copySelection(true) });
  }
  items.push({ label: t('editor:menu.copy'), shortcut: key('⌘C'), disabled: empty, divided: !rw, action: () => copySelection(false) });
  if (rw) items.push({ label: t('editor:menu.paste'), shortcut: key('⌘V'), action: paste });
  if (rw && props.pasteFormat) items.push({ label: t('editor:menu.pastePlain'), shortcut: keyOf('editor.pastePlain'), action: act((v) => { void pastePlain(v); }) });
  items.push({ label: t('editor:menu.selectAll'), shortcut: key('⌘A'), action: act(selectAll) });
  if (props.runActions) {
    items.push({ label: t(empty ? 'editor:menu.runAll' : 'editor:menu.runSelection'), shortcut: keyOf('editor.run'), divided: true, action: () => { const r = runnable(view!); emit('run', r.text, r.from); } });
    items.push({ label: t('editor:menu.runStatement'), shortcut: keyOf('editor.runStatement'), action: () => emit('runStatement', view!.state.doc.toString(), view!.state.selection.main.head) });
    if (props.stepRun) items.push({ label: t('editor:menu.runStepByStep'), shortcut: keyOf(STEP_RUN), action: () => { const r = runnable(view!); emit('runSteps', r.text, r.from); } });
    items.push({ label: t('editor:menu.planEstimated'), shortcut: keyOf('editor.planEstimated'), action: () => { const r = runnable(view!); emit('plan', r.text, false, r.from); } });
    items.push({ label: t('editor:menu.planActual'), shortcut: keyOf('editor.planActual'), action: () => { const r = runnable(view!); emit('plan', r.text, true, r.from); } });
  }
  if (rw) {
    items.push({ label: t('editor:menu.comment'), shortcut: keyOf('editor.comment'), divided: true, action: act(toggleComment) });
    if (props.runActions) items.push({ label: t('editor:menu.format'), shortcut: keyOf('editor.format'), action: () => emit('format') });
    if (props.runActions && props.syntaxCheck) items.push({ label: t('editor:menu.checkSyntax'), shortcut: keyOf(CHECK_SYNTAX), action: () => { const r = runnable(view!); emit('checkSyntax', r.text, r.from); } });
    const wrap = empty ? undefined : props.snippets.find((s) => s.wrap);
    if (wrap) items.push({ label: t('editor:menu.noFormat'), action: act((v) => wrapWith(v, wrap)) });
  }
  items.push({ label: t('editor:menu.find'), shortcut: keyOf('editor.find'), divided: !rw, action: act(openSearchPanel) });
  items.push({ label: t('editor:menu.gotoLine'), shortcut: keyOf('editor.gotoLine'), action: act(gotoLine) });
  const extra = props.menuItems?.() ?? [];
  if (extra.length) items.push({ ...extra[0], divided: true }, ...extra.slice(1));
  menu.value = { x: e.clientX, y: e.clientY, items };
}

/** Take away the marks of one rule (`source`), at once: every other one
 *  stays where it is now. */
function dropDiagnostics(source: string) {
  if (!view) return;
  const keep: Diagnostic[] = [];
  let dropped = false;
  forEachDiagnostic(view.state, (d, from, to) => {
    if (d.source === source) dropped = true;
    else keep.push({ ...d, from, to });
  });
  if (dropped) view.dispatch(setDiagnostics(view.state, keep));
}

/** Add `text` at the end, on lines of its own, and show it selected. */
function appendText(text: string) {
  if (!view) return;
  const doc = view.state.doc;
  const body = text.replace(/\s+$/, '');
  const sep = doc.length === 0 ? '' : doc.toString().endsWith('\n\n') ? '' : doc.toString().endsWith('\n') ? '\n' : '\n\n';
  const from = doc.length + sep.length;
  view.dispatch({
    changes: { from: doc.length, insert: sep + body + '\n' },
    selection: { anchor: from, head: from + body.length },
    scrollIntoView: true,
  });
  view.focus();
}

/** Replace the whole text (one undoable change). */
function replaceAll(text: string) {
  if (!view) return;
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: text }, scrollIntoView: true });
  view.focus();
}

/** Format the selection (or everything) as one change that ⌘Z undoes.
 *  `fmt` turns text into formatted text; it may throw with the reason. */
async function format(fmt: (text: string) => Promise<string>) {
  if (!view) return;
  const sel = view.state.selection.main;
  const [from, to] = sel.empty ? [0, view.state.doc.length] : [sel.from, sel.to];
  const before = view.state.sliceDoc(from, to);
  const after = await fmt(before);
  if (after === before || !view) return;
  view.dispatch({ changes: { from, to, insert: after }, selection: { anchor: from, head: from + after.length } });
  view.focus();
}

defineExpose({
  focus: () => view?.focus(),
  runnableText: () => (view ? runnableText(view) : props.modelValue),
  runnable: () => (view ? runnable(view) : { text: props.modelValue, from: 0 }),
  /** The cursor, as an index into the text. */
  cursor: () => view?.state.selection.main.head ?? 0,
  /** 1-based line of a position of the text. */
  lineAt: (pos: number) => (view ? view.state.doc.lineAt(Math.min(Math.max(0, pos), view.state.doc.length)).number : 1),
  /** Put the cursor at `pos` (or at the start of 1-based `line`) and show it.
   *  With `line` and 1-based `column`, select `length` from there (a find in
   *  files hit), kept inside the line. */
  goTo: (o: { pos?: number | null; line?: number | null; column?: number | null; length?: number }) => {
    if (!view) return;
    const doc = view.state.doc;
    if (o.pos == null && o.line != null && o.column != null) {
      const l = doc.line(Math.min(Math.max(1, o.line), doc.lines));
      view.dispatch({ selection: spotRange(l.from, l.length, o.column, o.length ?? 0), scrollIntoView: true });
      view.focus();
      return;
    }
    const at = o.pos != null ? Math.min(Math.max(0, o.pos), doc.length)
      : o.line != null ? doc.line(Math.min(Math.max(1, o.line), doc.lines)).from : null;
    if (at === null) return;
    view.dispatch({ selection: { anchor: at }, scrollIntoView: true });
    view.focus();
  },
  selectionText: () => {
    if (!view) return '';
    const r = view.state.selection.main;
    return r.empty ? '' : view.state.sliceDoc(r.from, r.to);
  },
  appendText,
  replaceAll,
  format,
  /** The text from `from` to `to` (what a run took, to see it is still there). */
  sliceText: (from: number, to: number) => (view ? view.state.sliceDoc(from, to) : props.modelValue.slice(from, to)),
  /** Show `corrected` over `original` (which sits at `from`) as changes to accept or reject; the text stays as it is until then. False: nothing to propose or the text moved. */
  proposeEdit: (o: { from: number; original: string; corrected: string }) => {
    if (!view) return false;
    const labels = {
      title: t('editor:proposal.title'), accept: t('editor:proposal.accept'), reject: t('editor:proposal.reject'),
      acceptAll: t('editor:proposal.acceptAll'), rejectAll: t('editor:proposal.rejectAll'),
    };
    return propose(view, { ...o, labels });
  },
  acceptProposal: () => { if (view) acceptProposal(view); },
  cancelProposal: () => { if (view) cancelProposal(view); },
  /** Lint now (new marks of "Verificar sintaxis"), not after the delay. */
  relint: () => { if (view) forceLinting(view); },
  dropDiagnostics,
});
</script>

<template>
  <div ref="host" class="ce" :class="{ 'ce-lens-busy': lensBusy }" @contextmenu.prevent="openMenu" />
  <ContextMenu v-if="menu" :x="menu.x" :y="menu.y" :items="menu.items" @close="menu = null" />
</template>

<style scoped>
.ce { height: 100%; min-height: 0; overflow: hidden; }
/* While a run goes on, the lenses wait (as the Run button does). */
.ce-lens-busy :deep(.cm-run-lens) { opacity: 0.45; }
.ce-lens-busy :deep(.cm-run-lens-action) { cursor: default; text-decoration: none; color: inherit; }
</style>
