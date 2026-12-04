import { invoke } from '@tauri-apps/api/core';

// Saved ER diagrams: the "Diagramas" node of a database (src-tauri/src/commands/saved_diagrams.rs,
// crates/dbine-core/src/state.rs `SavedDiagram`, docs/er-diagram.md). Each one keeps the tables it
// shows, where, the zoom and a note per table; never pending edits.

/** A table of the diagram: its schema (null when the engine has none) and name. */
export interface DiagramRef { schema: string | null; name: string }

/** The canvas' zoom (`k`) and pan. */
export interface DiagramView { k: number; x: number; y: number }

/** The diagram's own document (the backend stores it as is: read it with `readLayout`). */
export interface DiagramLayout {
  version: 1;
  /** The tables it shows; null: every table of the database, new ones included. */
  tables: DiagramRef[] | null;
  /** Each card's top-left corner on the canvas. */
  positions: (DiagramRef & { x: number; y: number })[];
  view: DiagramView | null;
  notes: (DiagramRef & { text: string })[];
}

export interface SavedDiagram {
  id: string;
  connection_id: string;
  database: string;
  name: string;
  /** As stored: read it with `readLayout` (null: a document that couldn't be read). */
  layout: unknown;
  created_at: string;
  updated_at: string;
}

export const savedDiagramsApi = {
  list: (connectionId: string, database: string) =>
    invoke<SavedDiagram[]>('list_saved_diagrams', { args: { connection_id: connectionId, database } }),
  get: (id: string) => invoke<SavedDiagram>('get_saved_diagram', { args: { id } }),
  /** Creates one (empty id) or updates one that exists; a diagram that no longer exists is `not_found`. */
  save: (diagram: SavedDiagram) => invoke<SavedDiagram>('save_saved_diagram', { args: { diagram } }),
  /** A tab's autosave: the layout only, over the version it read (`expectedUpdatedAt`). Saved
   *  elsewhere since: `written` false and the stored diagram; gone: `not_found`. */
  saveLayout: (id: string, layout: DiagramLayout, expectedUpdatedAt: string | null) =>
    invoke<{ diagram: SavedDiagram; written: boolean }>('save_saved_diagram_layout', {
      args: { id, layout, expected_updated_at: expectedUpdatedAt },
    }),
  rename: (id: string, name: string) => invoke<SavedDiagram>('rename_saved_diagram', { args: { id, name } }),
  duplicate: (id: string, name: string) => invoke<SavedDiagram>('duplicate_saved_diagram', { args: { id, name } }),
  delete: (id: string) => invoke<void>('delete_saved_diagram', { args: { id } }),
};
