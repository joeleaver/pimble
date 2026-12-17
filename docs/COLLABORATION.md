# Collaboration shape: the invariants of the editing path

Read before touching the editor, panes, `doc_session.rs` or anything that sends or
receives a document's updates in the app (moved from `CLAUDE.md` 2026-12-17). Every point is an invariant to keep.


- The app has FOUR pane slots, each with its own `EditorHandle` in a thread-local table
  keyed by `PaneId` (`pimble-app/src/editor.rs`: `editor(pane)`, `focused_editor`), and its
  own collaboration session while it holds a document. rinch's `Editor {}` is mounted
  exactly four times in the app's life and never re-parented (see "Split view").
- Local edits: a pane's outbound closure -> `doc_session::send` ->
  `BackendCommand::BroadcastChanges { update }` -> `Pimble::apply` (`applyEdit`) -> server
  persists and relays on the store's subscription -> peers' listeners hand it over as
  `BackendEvent::RemoteChanges { store_id, node_id, update }` -> `doc_session::received` ->
  `collab_receive` of every pane holding that node (and the board, sheet, discussion and
  in-text views holding it). `crates/pimble-app/src/doc_session.rs` is the one plumbing
  for every view of a document: send, ask (reconcile), the answer, remote updates, and
  reconciling after a reconnect or a `Resynced` store. The queues under it
  (`protocol/channels.rs`, one pair for both targets) are unbounded; what may be dropped
  behind a long one (presence, a picture's bytes) is named there and nowhere else. The same
  delta also goes to every other pane of the window holding the node (the server does not
  relay back to the sender), a turn later (`editor::hand_across`: handed over from inside the edit, rinch's
  editor handle panicked on a `RefCell` in the browser); a pane never receives its own
  delta.
- There is no subscription per node (removed 2026-11-02, docs/API_CONTRACT.md wave 5):
  a store's subscription (`Pimble::watch`) carries every document's update, and the
  listener skips the ones this window's views made (`commands::change_events`). A pane
  opening a note another pane holds joins from that pane's `collab_snapshot`, never from
  the API's document cache: two panes each hosting an empty document would merge into two
  paragraphs.
- Rows hold entries, not documents (docs/STRUCTURE_INDEX_CONTRACT.md, wave 4):
  `AppStore::node_data` holds `Signal<NodeEntry>`, a label comes from the entry's
  `first_line`, and there is no per-row content cache. A pane asks for its node (`GetNode`)
  and the answer opens its view; every other reader of a row's content reads its view's
  document.
- Never wrap the editor in a document-model layer in the sync path. Never call
  `load_html`/`load_doc` on a collaborating editor.
- A document this device may only read is locked with rinch's `EditorHandle::set_read_only`
  (joeleaver/rinch#832), driven by an effect per pane in `pane_view/pane.rs` over
  `AppStore::node_access` of that pane's node (`editor::set_read_only`), so a role that
  changes while the document is open flips it in every pane holding it; remote changes keep
  applying while locked. The outbound closure's access
  guard is the invariant, not the mechanism.
- Rinch's collab scope (at `51cb7c7`) is text blocks (paragraph, heading, code block),
  nested bullet and ordered lists, block quotes, tables (rows and columns with identities,
  so concurrent row and column edits keep the grid rectangular), horizontal rules, the
  inline atoms image and hard break, and the starter-kit marks (bold, italic, underline,
  strike, code, link, highlight, text colour, sub/superscript). Task lists fail loudly;
  a picture is an `image` whose `src` is a `pimble-blob:` URL, its bytes a blob beside the
  store (`docs/IMAGES_CONTRACT.md`; blobs replicate since its waves 2 and 3, 2026-11-13). `pimble_crdt::Block` is
  the scope as data, less rules, hard breaks and images (nothing builds those from outside
  yet); `NodeDoc::from_blocks` builds a document from it (the importer's way in, and RTF
  tables arrive as tables). The toolbar has a quote button and table buttons.
- Markdown input shortcuts (`# `, `- `, `1. `, `> `, a code fence, `**bold**`, ...) are
  rinch's input rules less the task list (`markdown_shortcuts.rs`), and no command makes a
  task list (`task_lists.rs` overrides rinch's `toggleTaskList`; rinch #3062 dropped its
  Ctrl+Shift+7).
- rinch's editor keeps only Chrome's keys (rinch #3062): Pimble binds back what it advertises
  (`editor_keys.rs`: Ctrl+Shift+B is the toolbar's quote toggle, Tab indents in lists and
  tables), and the explorer binds PageUp/PageDown and Ctrl+A itself (`tree_pages.rs`).
- Spellcheck (`spelling.rs`): rinch's, leaving code out; the system checker on the desktop
  (Windows and macOS platform checkers, Linux Hunspell with the bundled `en_US` from
  `assets/dictionaries/` as the fallback), the same `en_US` fetched in the browser. Added
  words stay on the device (`<data dir>/pimble/dictionary.txt`, `localStorage`
  `pimble.dictionary`) and never sync. rinch does not check a read-only editor.
- Pictures (`crates/pimble-app/src/pictures.rs`, both targets): a paste, a drop and Edit >
  "Insert Image..." all end in `add_picture`, which sends `BackendCommand::PutBlob`
  (`pimble_image::fit`, then `putBlob`, beside the command loop) and inserts the image at
  the anchored place when `BlobStored` brings the URL; nothing but that URL enters a
  document, and `PicturesPlugin` strips every other `<img>` from pasted HTML. Showing is
  one rinch scheme loader for `pimble-blob:` on the desktop and in the browser, answering
  from a cache that `GetBlob`/`BlobLoaded` fill through the server (never the blob file)
  and calling `rinch::image::reload_image` when the bytes arrive.
