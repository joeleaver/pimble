# File > Import

Joe, 2026-10-09: import options on the File menu, at least RTF, Word and Scrivener; where
an import lands is a choice made at import time; not desktop only. Word means `.docx`
only (legacy `.doc` is not read).

## What a person does

File > "Import RTF...", "Import Word Document...", "Import Scrivener Project...", on the
desktop and in the browser.

1. **Pick.** RTF and Word are a file; a Scrivener project is its `.scriv` directory (a
   folder dialog on the desktop, a directory input in the browser). Only the files the
   import reads are read: a project's `.scrivx` and each item's
   `Files/Data/{uuid}/content.rtf`, never its snapshots, backups or media.
2. **Choose where.** A modal names what was picked and offers both:
   - "Import under "<node>"": the selected node (a store row means its root; a mount
     means its source). Offered only when something is selected that this device may
     write.
   - "Import into a new store" with a name (defaults to the file's name): on the desktop
     a save dialog places the `.pimble` directory, as "New Store..." does; in the browser
     an encrypted store on the account, as the explorer's `+` makes. The import runs when
     that store opens.
3. **It arrives.** One node per file (titled after it), or for Scrivener one folder named
   after the project with the binder beneath. A notice says how many notes; the parent
   opens.

## Scrivener

- The binder comes in under one folder named after the project; its Trash and the
  top-level "Recovered Files" folders Scrivener makes after a crash are left out (Joe,
  2026-10-09).
- A label is a tag with the label's name, and its color goes where the project shows
  it: `Settings/ui-common.xml` `<Labels><Binder>Yes` makes it the row color,
  `<Icons>Yes` the icon and title color (both when both). A project without that file,
  or showing labels nowhere in the binder, gets the icon and title color.
- The RTF reader keeps line breaks, typed rules (`=====`, `-----`, `***`) as rules,
  `=== Title ===` as a level-2 heading, typed bullets (`•`, `- `) and Scrivener for
  Windows' one-list-per-bullet as one list; it leaves out near-black text color and
  white or black highlights (the theme's own colors read better on both themes).

## Background colors

A node may have a row color (`custom_keys::BACKGROUND`, `#rrggbb`) beside its icon and
title color (`COLOR`): the whole row in the tree is tinted, indent included, behind the
chevron, icon and title, which keep the theme's colors. Set from the row's
"Appearance..." ("Background", a palette of soft colors, or "None"; the icon and title color is "Text"), by the Scrivener import,
or by any client writing the key. `appearance::row_background` draws it: nearly as
given on the light theme, a translucent tint on the dark one, a dark color lifted
first; the selected row shows its selection through it. Both apps (Joe, 2026-10-09).

## How it is built

- `pimble-import` parses into an `Imported` tree (title, type, blocks, icon, color,
  tags, children) and touches no store; it builds for wasm with default features off.
  `store` (the CLI's `import-scrivener`) writes a tree into a new store on disk.
- `BackendCommand::Import` carries the picked files to the backend, which parses them
  and writes the tree with `pimble_app::import::write`: per node `CreateNode`, `GetNode`,
  then one `ApplyUpdate` (an answered `applyEdit`) carrying the update that sets the node's type, explicit
  title, icon, color, tags and blocks on the document the server made. These are the
  commands the app already writes with, routed as any other: through `process_command`
  on the desktop, and in the browser through the same routing as every command (the
  vault client for an encrypted store, refusals for a reader included). So an import is
  an ordinary edit in a plain store, an encrypted one, a share or a replica, and reaches
  other devices the way typing does. Nothing is hosted as a side effect.
- An import runs beside the command line, a task of its own (`commands/importing.rs`,
  the same on the desktop and in the browser): its own commands run one after another,
  in order, and everything the window sends meanwhile keeps its turn, so typing during a
  long import reaches the server as it is typed, and a save asked after it (quitting
  asks for one) is answered after what was typed, not after the import (until
  2026-12-17 the import held the line for its whole run). What the person does to the
  import's notes while it runs merges as any two edits do: a note renamed or moved keeps
  that, and its children still go under it wherever it went. Once a note the import is
  filling is deleted or moved to another store, what was still to go in it is left out and
  named in the notice (the server makes nothing under a deleted note), and the rest of the
  import goes on; Put Back brings the note back with what was made in it. Quitting stops an import
  where it is: the notes made so far stay, and the rest is not made.
- Answers `Imported { node_id, count, left_out }`, or `ImportFailed` with a sentence when
  nothing was made (the picked files could not be read, or the top note could not be
  created).

## What cannot be written

One file another program holds (a sync tool or a virus scanner, on Windows) must not cost
the rest of the import. The disk layer waits for such a file first (`pimble_host`'s
`disk/held.rs`, about two and a half seconds); what still fails is left out and the import
goes on:

- **A note that cannot be created** is left out with everything under it, and its siblings
  go on. `CreateNode` is never sent twice: an answer that was lost may have made the note.
- **A note whose file cannot be written yet** is made all the same. `createNode` answers
  its id with `unsaved`, the reason no file holds it, and the server tries again every 30
  seconds while the store is open (`docs/DOCS_AT_REST_CONTRACT.md`, "When a file cannot be
  written"). The import fills it like any other.
- **A note whose text cannot be written**, tried twice, stands with its title, and what is
  under it is still imported.
- **A picture that cannot be stored** is left out of its note.
- **Three notes in a row** that fail or are not saved end it: the folder is taking no
  writes, and the rest is counted as left out.

Last, the import asks the server to write everything now (`saveStore`) and counts the notes
no file holds yet. The notice in the status bar says all of it, for two minutes: `Imported
"Book" (703 notes). 3 notes were left out: "A", "B" and "C". The reason: ...` (up to three
titles, then a count). The log has the counts and the first reason, never a title.

## Limits

- Pictures in RTF and Word are skipped (images wave 5); legacy `.doc` is not read.
