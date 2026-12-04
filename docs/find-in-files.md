# Find in files

Searches for a text or a regular expression in the files of your
[projects](projects.md), the scripts of the [Library](library.md) and every
connection's saved queries, all at once.

## Where it is

- The **magnifier** in the activity bar, on the left.
- **Find in files** in the command palette.
- **Cmd+Shift+F** on macOS, **Ctrl+Shift+F** on Windows and Linux (it can be
  changed in **Settings › Keyboard shortcuts**).

Type the text and press **Enter**: nothing is searched while you type. The
panel keeps the search and its results when you switch to another view of the
sidebar and back.

## What it searches

- **Projects:** every file of every linked project, read from disk. It skips
  the `.git` folder, symbolic links, binary files, files that aren't UTF-8
  text and files over 5 MB. A project whose folder is gone is skipped.
- **Library:** the text of every script.
- **Saved queries:** the text of every saved query of every connection (the
  **Queries** node under each database).

## Options

The buttons beside the box turn each option on or off; with a text in the
box, changing one searches again.

- **Aa** (**Match case**): capitals and lower case count.
- **ab** (**Whole word**): the characters just before and after the match
  can't be letters, digits or `_` (`id` doesn't match `user_id`).
- **.\*** (**Regular expression**): the text is a regular expression (Rust's
  `regex` syntax). An invalid one says why under the box.

The search goes one line at a time: a match never spans lines, and a regular
expression that matches an empty text (`^`, `$`, `\b`) finds nothing.

## The results

Under the box, **N results in M files** sums them up. The results come in
three sections, **Projects**, **Library** and **Saved queries**, grouped by
file, script or query, each with its number of results; a click on a group
folds it. Each result shows its line and column and the line's text with the
match highlighted.

A search stops at the first **5,000** results and says so: narrow it down to
see the rest.

A click on a result opens it with the match selected:

- A project's file opens in its tab, at the line.
- A saved query opens in its tab, at the line.
- A Library script opens in its edit dialog, at the line.
- A notebook (`.ipynb`) opens as a notebook.

If the text changed since the search, the selection stays inside the line it
named.
