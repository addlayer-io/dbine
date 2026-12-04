# ER diagram

The ER diagram draws a database's tables as cards, with their columns, keys
and types, and its foreign keys as lines from the referencing column to the
referenced one. It opens from a database's menu in the explorer
(**Diagrama ER**), and saved diagrams open from **Diagramas** under the
database.

## Viewing

- **Layout:** the first time, the tables are laid out automatically: the
  referenced tables to the left of the ones that point to them, tables without
  relations in a grid below. **Reordenar** lays everything out again; cards
  can also be dragged one by one.
- **Moving around:** drag the canvas to pan; pinch or ⌘/Ctrl + wheel zooms.
  **F** fits the diagram to the view and **0** goes back to 100 %. The
  minimap, at the bottom right, shows where the view is.
- **Search:** the toolbar's search box finds tables by name; Enter goes to the
  next match.
- **Schemas:** on engines with several schemas, the schema list shows only the
  ones you pick, each with its colour.
- **Solo claves:** cards show only their key columns (primary keys, foreign
  keys and the columns referenced). Tables with many columns start collapsed
  either way, with a footer that opens them.
- **The selected table:** a click selects a table and lights up its relations.
  The side panel lists its columns, keys, indexes and relations; a referenced
  table there is a link to it. A double click opens the table's data.
- **Export:** **Exportar** saves the diagram, as it is on the screen, as an SVG
  or PNG image.

## Saved diagrams

A database can keep any number of saved diagrams, listed under the database in
the explorer as **Diagramas**.

- **Nuevo diagrama** (the node's menu) saves a diagram of the whole database at
  once, with a free name ("Diagrama", "Diagrama 2"…), and opens it. The
  database's own diagram (**Diagrama ER**) is not saved, but **Guardar
  diagrama…** in its toolbar saves it, as it is, under a name.
- **What it keeps:** the tables it shows, where each card is, the zoom and pan,
  and a note per table. It never keeps data, and never changes not applied yet.
- **Autosave:** a saved diagram saves itself a second after each change: a card
  moved, the zoom, a note, the tables it shows. It opens where it was left.
- **Tablas:** the toolbar's **Tablas** picks the tables the diagram shows, with
  a filter for long lists. **Todas las tablas** shows every table of the
  database, including the ones created later; a diagram with picked tables
  shows only those, so a new table appears only once you pick it.
- **New tables:** a table that wasn't in the diagram before (picked in
  **Tablas**, or new in the database) is placed under the other cards. The
  cards that were there keep their place: nothing is laid out again until you
  press **Reordenar**.
- **Notes:** select a table and write its note in the side panel. A card with a
  note shows a note mark in its header, with the note as its tooltip. Notes
  aren't exported with the image.
- **Rename, duplicate, delete:** from the diagram's menu in the explorer.
  Deleting a diagram never changes the database.
- **Sync:** saved diagrams travel with the cloud backup ([sync.md](sync.md)),
  like saved queries. The ones of an opened file's connection and of DBine
  Enterprise connections stay on this computer, and a company's are deleted
  with the rest of its data when access ends. A diagram is deleted with its
  connection.
