# Pimble - Claude Context

This file provides context for Claude Code sessions working on this project.
Read `docs/NEXT_SESSION.md` first (where things stand, the open decision, how to verify), then `docs/RESTART_PLAN.md`: it holds the vision, the diagnosis of what went wrong,
and the ordered plan.

## Project Overview

Pimble is an **offline-first personal information manager**:
- Nodes in a tree inside a store; stores are `.pimble` directories
- CRDT node content so devices and people can edit concurrently and merge
- Rust backend, **rinch** UI (the Slint and Makepad UIs are gone)
- Embedded JSON-RPC server (jsonrpsee over WebSocket) between UI and store
- Mounts: any subtree of any store can appear in any other store's tree
- Search: keyword (rhypedb full-text) and semantic (chunked embeddings, `semantic` feature)
- WASM plugin system for node types (skeleton)

## Rules

- **rinch comes from GitHub `main`** (`joeleaver/rinch`), never a `path` dependency on
  `/home/joe/dev/rinch`. That directory is off limits. To read rinch source use the cargo
  checkout under `~/.cargo/git/checkouts/` or a fresh clone in the scratchpad. Move the
  pinned revision with `cargo update rinch rinch-tabler-icons rinch-editor-core`, and in
  `web/` and `plugins/` with `cargo update -p rinch --precise <sha>`: all three locks pin
  the same revision (`scripts/ci/check-rinch-pins.sh`, run by CI).
- rinch fixes go upstream as pull requests; point `Cargo.toml` at the branch until merged.
- Always build and run `pimble-app` with `--release`; debug builds are unusably slow.
- **Nothing is hosted unless the person asked for it.** Only "Host on Pimble Cloud..."
  (`cloudHostStore`) uploads a store, and it uploads that store. No feature may put data on
  Pimble Cloud as a side effect: sharing an unhosted store goes through the relay (Pimble
  Cloud stores nothing) or is refused with a sentence that says so (Joe, 2026-09-18).
  The one exception is a person's own state (discussions' read state, their place in each
  node: the personal document), which is account data encrypted for their own devices. Signing in counts as asking for it to be synced, and a switch
  turns that off. No store content is ever uploaded because someone signed in (Joe,
  2026-10-21, docs/DISCUSSIONS_CONTRACT.md section 8). Notifications are the same kind of
  account data (Joe, 2026-11-23, docs/NOTIFICATIONS_CONTRACT.md): notices sealed to their
  recipient and the opaque ids of watched documents, on with signing in, with a switch.
- **Everything is co-editable.** Every piece of a person's data (a node's text, its place in
  the tree, its title and metadata, a plugin's JSON) lives in a CRDT document that everyone
  with edit rights edits directly, and edits merge on their own. No projections, mirrors,
  op logs, "let's just make a copy that someone keeps in step", or paths where one party's
  device interprets another's edits. A feature that seems to need one has the wrong design;
  say so and stop (Joe, 2026-09-17, after the phase 2b share mirror was built and rejected).
- One way to write node content. If a second path appears, one of them is a bug.
- Work lands on `develop` through reviewed pull requests, and `master` moves only by
  promotion (see "CI" at the end). Nobody pushes to `develop` or `master` directly; the
  one branch push is a promotion, a fast-forward of `master` (a release adds its tag and the
  deploy, `docs/DEPLOY.md`).
- Every time a version is promoted (a deploy, or a promotion of `master` that changes what ships),
  cut a desktop release too: bump the workspace version, tag `v<version>` on `master`, push
  the tag, check the Release run and the download page (`docs/DEPLOY.md`, "A desktop
  release with every version").

## Current design (2026-09-21, branch `node-document`)

**Every node is one yrs document, and that is the only CRDT in a store.** There is no store
document: the tree is the graph of node documents. Contract:
`docs/NODE_DOCUMENT_CONTRACT.md`. There is no Automerge anywhere in the stack. A store from
before node documents (`store.yrs` beside `nodes/`) is migrated when it opens, once and one
way (`store.yrs` becomes `store.yrs.migrated`): back it up first, and move every device and
the hosted server to this version together.

| Crate | Purpose | Status |
| --- | --- | --- |
| `pimble-core` | Node, Store, Workspace, MountRef types | Complete |
| `pimble-crdt` | `NodeDoc` (one node: content, fields, children, plugin data) and `Tree` (the documents of a store as a tree, with their structure index: one derived `Entry` per document, `index/`); `StoreDocument` survives only for the migration to read | Complete |
| `pimble-api` | the one API every client uses (`Pimble`, docs/API_CONTRACT.md): per held store, the entries it has heard of (`held::entries`, kept fresh by docs/STRUCTURE_INDEX_FRESHNESS.md) and at most 64 decoded documents (`held::doc_cache`, least recently used out); the one write, names and links, recipes, presence | Complete |
| `pimble-store` | `LocalStore` (`nodes/{id}.yrs`, migration at open, partial replicas, the document cache: documents at rest), vault stores (logs, snapshots, per-document keys, scope sets), `StoreManager` | Complete |
| `pimble-rpc` / `pimble-server` / `pimble-client` | RPC protocol, embedded server, WebSocket client | Complete |
| `pimble-search` | rhypedb index per store: keyword (`@fulltext`, BM25), chunked embeddings behind `semantic`, backlinks | Complete |
| `pimble-plugins` | `index_units_for`: search units per built-in node type; the WASM host (`docs/PLUGINS_CONTRACT.md`) to come behind the `wasm-host` feature, which pulls in wasmtime and is off by default | Search units done; host not started |
| `pimble-app` | UI library (desktop and web) plus the `pimble` desktop binary | Works: two-window live editing, persistence, local and remote mounts, replica sync UI |
| `pimble-cli` | server, stores, nodes, mounts, replica sync, search | Complete |
| `pimble-mcp` | the MCP tools: an LLM reads, searches and writes the open stores, canvases included (`docs/MCP_CONTRACT.md`). A library served over Streamable HTTP at `/mcp` by whichever process runs the local server (the app, or a `pimble-mcp` that started it), one API per agent, the agent's key as the bearer token; the binary is a stdio bridge to that `/mcp` | Built; HTTP 2026-12-07 |
| `pimble-import` | Scrivener + RTF import | Complete |
| `pimble-ui` | rinch components with no app state, drawn alike by the app and plugins: presence chips and dots, icons, theme colors | Complete |
| `pimble-themes` | document themes as data: the token table (today's look as every default), typed checks, the nine built-ins, bases, the theme in force on a chain, `draw` to `--pd-*` properties and modifier classes, the bundled fonts (`docs/THEMES_CONTRACT.md`) | Wave 1 done; theme nodes, app themes to come |
| `pimble-plugin-abi` / `-host` / `-sdk` | plugins: the ABI (9: entries only, `ApiCall::Entries`/`ChildEntries`/`AllEntries`/`MatchNodes`; externally tagged `ApiReply`; icons from the host, `Query::Icon`, since a plugin builds `pimble-ui` without its `icon-table` feature), the host (wasmtime on the desktop, the page's WebAssembly in the browser), the guest SDK in the `plugins/` workspace (with `hello-viewer`, `stuck-viewer`, `kanban-viewer`, `todo-viewer`, `timeline-viewer`; `scripts/plugins/install.sh`; viewers share `pimble_ui::viewer`, the kanban's look) | Desktop and browser hosts built (docs/PLUGINS_CONTRACT.md) |
| `pimble-cloud` | Pimble Cloud accounts service: users, sessions, verification mail, hosted stores, grants, keys, JWTs | Complete (phases 1 and 2a) |
| `pimble-crypto` | client-side cryptography: password-derived keys, account keys, envelopes, blobs | Complete |
| `web/` (`pimble-web`) | the same UI built for the browser with trunk, over the same Pimble server run in a worker (`crates/pimble-worker`, docs/ONE_CODEBASE_CONTRACT.md); its own cargo workspace; the account pages | Complete (one code base, wave 5) |

A node's document (`pimble_crdt::NodeDoc`, stored as `nodes/{id}.yrs`) has five roots:
`content` and `meta` (rinch's rich text, untouched), `node` (type, title, `parent_id`,
timestamps, `deleted_at`, tags, custom), `children` (the ordered child ids) and `data` (a
plugin's JSON as nested yrs types). `pimble_crdt::Tree` holds a store's documents and makes
every structural edit as per-document updates (`TreeEdit`): a move is three documents'
updates, concurrent moves converge, and `Tree::repair` (deterministic, the same rules as
the old store document's) fixes what concurrency can leave behind. Deleting is a tombstone
(`deleted_at`) on the node and its subtree; `undeleteNode` takes it back.

`applyEdit` carries an update of any part of a node's document and is the one way anything
is written; the server merges it (`apply_node_update_from`), derives the notifications from
what changed (`pimble_crdt::rules::derive_changes`, mapped to `StoreChangeKind`: `ContentUpdated`, `NodeRenamed`, `NodeMoved`, ...), relays the
raw bytes, runs repair 250 ms after a structural merge, and flushes dirty documents on a
750 ms debounce and on stop. `syncNodes` is the one stateless reconcile (state vectors in,
diffs and the server's vectors out, plus the ids the caller did not name).
`syncStoreDocument`, `applyStoreUpdate`, `syncNodeContents`, `setNodeText` and
`ServerSyncManager` do not exist.
`NodeFields::into_node` (`pimble-crdt`) is the one mapping of a document's stored fields
to a `Node`; `LocalStore` reads nodes through it, on the desktop and in the browser's worker alike.

### Search index

Each open store has a rhypedb database at `<store>/index/rhypedb/`, derived and
disposable (`rebuildIndex` RPC, "Rebuild search index" in the View menu). The server feeds
it in-process from the same places it broadcasts change notifications, with a 2s per-node
debounce on content. Nodes index `title` and `text` with `@fulltext`. Semantic search is
on by default in `pimble-app` (`onnx-download`: the ONNX runtime is linked statically,
the int8 `all-MiniLM-L6-v2` model downloads once into the user's data dir under
`pimble/models`, and the server warms it before any store opens; it is loaded ONCE per process
(`pimble_search::embed`: one model, one worker in batches of 8 that steps aside for a query;
rhypedb is handed plain vectors, `ingest_vectors`/`search_vector`, and its schema has no
`@vectorize`, so no store loads a model; before 2026-11-12 every open store loaded its own,
about 600 MB each); if that fails the app
runs keyword-only). Measured on the 674-node family store after rhypedb #18: model ready
in about 4 s, peak 767 MB resident, UI responsive during the backfill. Content is chunked (about 200 words, block-aligned, heading context, per-chunk
hash so an edit re-embeds one chunk) into `Chunk` objects with `all-MiniLM-L6-v2`
embeddings. Chunking works over `IndexUnit`s (prose, heading, code, table row, field,
other) produced by `NodeDoc::units()` or a plugin's `index_units`, so tables and
structured node types can index later without redesign. Both fields use rhypedb's
`english` analyzer (stemming), and the last typed word is searched as a prefix term so
results update while typing (rhypedb #17).

### Structure index (Step 1 of docs/EFFICIENCY_STUDY.md, waves 0-5)

Contract: `docs/STRUCTURE_INDEX_CONTRACT.md`, freshness rules in
`docs/STRUCTURE_INDEX_FRESHNESS.md`. Every `Tree` keeps, beside its documents, a
`StructureIndex`: one `Entry` per held document (stored fields with the text's hashtags,
the children list as stored, the ids that left it, the first line, the kinds of plugin
data, the state vector, a version `(epoch, seq)`). It is derived and never stored: built at
open, refreshed by every path that changes a held document (`Tree::apply_update`, the
`DocMut` guard of `Tree::doc_mut`, every structural edit), and checked against the
documents by `Tree::check_index` (feature `index-check`, on in the server's tests). A held
document is a `HeldDoc`, which offers no `ydoc` or `data_root`, so nothing writes around
the index. Repair, listings, matches and attachments read entries. On the wire,
`listEntries`, `getEntries`, `allEntries` and `matchNodes` answer `NodeEntry`s (no
content); a notification carries the changed entry and the `at` it was stamped with.
`getChildren` and `getNodes` still answer whole nodes. Clients (`pimble_api`, the app's
rows, the MCP, the CLI, plugins since ABI 8) hold entries; a document is fetched only to
show, edit or read its content, into a cache of at most 64 per store. Measured in
`docs/EFFICIENCY_STUDY.md`, "Step 1, measured" (`cargo run -p pimble-server --release
--example index_memory -- <copy of a store>`).

### Documents at rest (Step 2 of docs/EFFICIENCY_STUDY.md, built 2026-12-10)

Contract: `docs/DOCS_AT_REST_CONTRACT.md`. A server holds every document's entry and only a
bounded working set of decoded documents. A held document is **resident** (decoded) or
**at rest** (its entry alone, the document in its file). Opening a store streams
`nodes/` into entries and decodes nothing (`Tree::from_entries`). `LocalStore`'s cache
(`local/cache.rs`) pins what is dirty and what presence says is open, and trims the rest
least recently used against `pimble_store::DOC_BUDGET` (2 MiB of file bytes per server,
across its stores). A write wakes what it needs: a `Tree` operation that would touch a
document at rest refuses with `CrdtError::AtRest(ids)` before changing anything, and
`LocalStore::resident` wakes those and runs it again. Reads that need fields or structure
read entries; reads of content `peek` (decode, read, drop). Never read `tree.resident(id)`
as "does the store hold it": that is `is_held`. Each computer keeps a private copy of every
document it writes in `<data dir>/pimble/stores/<id>/docs/`, merged in when a document is
read from its file, so a sync tool putting an older file over a newer one loses nothing;
it is never the store's truth (Joe, 2026-12-10). A document whose file and copy both lack
what its entry said is "regressed", and the server asks the store's link for it again.
Tests run at a zero budget (`pimble-store` feature `test-budget`;
`PIMBLE_TEST_DOC_BUDGET=unlimited` keeps everything).

### Format gate (built 2026-12-11)

Contract: `docs/FORMAT_GATE_CONTRACT.md`. A build reads and writes document formats
(`pimble_core::format`: `READS = 2`, `WRITES = 2` since the move to yrs 0.28). Every
connection announces its own in `X-Pimble-Format` (`reads=2; writes=2; app=<version>`) or
the `pimble_format` query parameter (the browser); none is 1/1. `serverInfo` answers
`formats`. A store's manifest holds `format` (absent = 1), raised when this server writes a
document file, and before announcing a merged update or a vault append or snapshot from a
writer of more; it is never lowered by any manifest write; the first raise to 2 makes the
manifest version 5 (open takes 3, 4, 5). What is judged is the store's *gate format*
(`StoreManager::gate_format`: a vault store's format; a local store's format or this
build's `writes`, the higher, since this build encodes what it sends in its own). A store
whose gate format is above a connection's `reads` is refused at every store-scoped RPC with
**-32012 `update_required`** (`{store_id, format, reads}`), and a subscription that no
longer reads it is ended before it is sent anything; a link whose remote reads less than
the gate format, or that is refused with -32012, stops (`SyncState::UpdateRequired { by:
Remote | This }`, badge "update required") until its link is started again. The relay's tunnel says
`"formats": true` in `serve` and then gets members opened with kind 4 (`format\ntoken`).
`openStore` on a manifest this build does not read is -32012 too, naming the store.

The app (`crates/pimble-app/src/update_required.rs`): `Connector::update_required` turns
every refused call into `BackendEvent::UpdateRequired`, kept in `AppStore::update_refused`;
that or the link's state puts a banner over the store's panes and a line in the status bar,
with **Update** (the desktop's updater, or the download page for a copy it does not manage;
in the browser `PimbleHub.checkForUpdate()` at once and a reload once
`pimble-update-ready` fires). A saved store a newer Pimble wrote reads `update required`
with the same Update and stays saved. Every `/api/v1/token` carries `X-Pimble-Format`, and
the accounts service keeps the last one per device for 30 days (`DeviceVersion`,
`pimble-cloud --device-versions`, docs/DEPLOY.md). Diagnosis only.

### Mounts (local, done 2026-09-14)

A mount node (`node_type = "mount"`, `MountRef { source_store, source_node, source_path,
source_remote }`
in `metadata.custom`) is a placeholder in the mounting store: `getNode` returns it with no
children or content, `getChildren` returns the source node's children, and
`GetChildrenResponse.store_id` names the store they live in. Every node the app holds is
addressed by that canonical `(StoreId, NodeId)`, so opening, editing, subscribing and
renaming through a mount hit the source store. Tree values are path addresses
(`node_{store}_{node}/{mount_store}_{mount_node}` per mount level) so the same node can
appear in several places; `parse_tree_value` returns the canonical pair. The server opens
a source store it needs (registry, then the `source_path` hint) and treats it as an
ordinary open store; the app discovers it via `listStores` when it sees an unknown store
id and adds it to the open-store list. Cycles are rejected at `createMount`. Creating a
child of a mount node is an error; the app creates under the source instead. Contract:
`docs/history/MOUNTS_CONTRACT.md`.

### Remote mounts (done 2026-09-15)

A mount whose source store is not on this machine resolves by making the source a replica
here and then resolving locally. `RpcHandler::resolve_mount` is the one resolution path
(`getMountState`, `getChildren` on a mount, `createMount`): the local chain first (open,
registry, `source_path`), then `MountRef.source_remote` (a URL only, filled by `createMount`
when the source is a linked replica), then the mounting store's own `sync.json` remote
(a store and the stores it mounts usually live on the same server). A remote candidate
means creating a replica exactly as `addRemoteStore` does (`create_replica_from`), in a
detached task; the RPC answers `Connecting` at once and a per-source in-flight set makes
two resolutions start one task. Mount state is derived from the source's link, never
stored: no link or `Synced` is `Live` (a `sync.json` naming a plain link not started yet is
a link that has not synced: the moment between opening a replica and starting its link
read `Live` over an empty replica until 2026-09-22); `Syncing`/`Offline` is `Cached { last_sync }` once
the link has ever synced (`SyncConfig.last_sync`, written on transitions into and out of
`Synced`) and `Connecting` until then; nothing to try or a failed attempt is
`Unavailable { reason }`. The server remembers which mounts it resolved per source
(`resolved_mounts`, pruned when the mounting store closes or the mount node is deleted)
and sends `StoreChangeKind::MountStateChanged { node_id, state }` on the mounting store
when the source's link changes category or a background creation ends; links never
forward it. A store opened implicitly (mount resolution, replica creation) gets everything
`openStore` gives one: index, sync link from `sync.json`, tree repair (`adopt_newly_opened`).
`getChildren` on a mount whose source is not open is an error naming the state. App:
"Mount Remote Store Here..." (the Add Remote Store modal with a target node; two RPCs,
`addRemoteStore` skipped when the store is already open here), label suffixes
"(connecting...)", "(offline copy)", "(unavailable)", and a same-kind dedup on
`MountStateChanged` (a down link flaps `Syncing`/`Offline` on every backoff tick). CLI:
`mount-remote-store`, `mount-state` prints all four states. Contract:
`docs/history/REMOTE_MOUNTS_CONTRACT.md`.

### Replica sync (local ↔ remote server, done 2026-09-15)

A local store can be a replica of the same store (same `StoreId`) on another Pimble
server. One `SyncLink` per linked store lives in the local server
(`pimble-server/src/sync_link.rs`), persisted as `<store>/sync.json` and restarted by
`openStore`. It reconciles with the stateless primitive (`syncNodes`: state vectors in,
diffs out; then push back only what the remote lacks; both notification channels are open
before the reconcile starts) and then shuttles live updates both ways: remote
`storeChanged` notifications carry the yrs bytes of the node document that changed and are
applied through the handler's own `apply_node_update_from` with
`client_id = "sync-link:<uuid>"`; local notifications reach the link through an in-process
broadcast and are forwarded unless their source is this link's own id, so an edit travels
a whole chain of servers; a bounce back to a server that already has the change is a no-op
merge there and sends nothing, which is what stops echo storms. `addRemoteStore` creates an empty replica
(never a fresh root: two roots for one store would merge into a duplicated tree) in
`<data dir>/pimble/replicas/<store id>.pimble` and links it; `setStoreSync` links or
unlinks an existing store. A store already open on this server is refused as a replica, and
a store cannot be linked to the server it lives on. `removeReplica` stops, closes and
deletes a replica (only inside the replicas directory; not while unsynced unless `force`).
Partial replication and TLS are not done. Contract:
`docs/history/SYNC_CONTRACT.md`; CLI: `server --addr --open --token-file`, `token`,
`add-remote-store`, `link-store`, `unlink-store`, `sync-state`, `remote-stores`,
`remove-replica`, `mount-remote-store`, `move-node`, `delete-node`, `PIMBLE_SERVER`,
`PIMBLE_TOKEN`. `set-node-text` is an `applyEdit` of `NodeDoc::replace_plain_text`
(an edit of the node's existing document). There is no `updateNodeContent` and no
`updateNodeMetadata` (removed 2026-11-02, docs/API_CONTRACT.md wave 0): a rename, tags, an
icon or a color is an `applyEdit` of the keys it names (`PimbleClient::edit_node`), and the
importer and the editor's seed of an empty document send `ApplyUpdate`, an answered
`applyEdit`.

### Hardening (done 2026-09-14)

Contract: `docs/history/HARDENING_CONTRACT.md`.

- **Auth at the HTTP edge** (`pimble-server/src/auth.rs`): any request with an `Origin`
  header is refused (403; browsers can open WebSockets to loopback), and a server with a
  token requires `Authorization: Bearer` or `X-Api-Key` (401). A server without a token
  refuses to bind beyond loopback; the app's embedded server is tokenless on
  `127.0.0.1:7462`. Server token file: `<config dir>/pimble/server-token`.
- **Credentials** a server uses for remotes live in `<config dir>/pimble/credentials.json`
  (0600, keyed by origin), saved after a connection with them succeeds. Never in
  `sync.json` (always `auth: none`), never in an RPC response. Clients never connect to a
  remote: `listRemoteStores` goes through the local server.
- **No-op updates change nothing.** A yrs diff is never empty (`[0, 0]` plus the whole delete
  set), so `is_empty()` checks on diffs are always wrong. `NodeDoc::apply_update` reports
  whether a merge changed anything (and what: structure, content, data), and
  `diff_if_peer_lacks_it` decides whether a reconcile pushes. A reconnect between synced
  servers sends no edits.
- **Tree repair** (`Tree::repair`, deterministic, surgical list edits, per scope root on a
  partial replica) runs at open and 250 ms after a structural merge; what it changed is
  broadcast per document with `source_client_id: None`. `validate_tree` reports exactly
  what repair fixes.
- **Notifications name parents** (`NodeCreated`/`NodeDeleted { parent_id }`, `NodeMoved {
  old_parent_id, new_parent_id }`, `TreeStructure { node_ids }`). The app fetches nothing
  again for them (docs/API_CONTRACT.md wave 5): `pimble_api::Affected::of` says which rows
  and lists a change touched, `Pimble::shown` reads them from the entries the API holds
  after taking it (a node made elsewhere is held from the update that announces it; a
  moved subtree's access is derived again from its new parent, `Change::Rejudged`), and
  `BackendEvent::Shown` reaches `events::apply_view`, the one place the tree takes a
  change: rows it shows, lists it loaded (a store's shown roots always), every loaded mount
  of them, subtrees gone. This window's own structural calls show theirs before their
  answer (`Pimble::shown_after`); the browser runs the same server and the same
  adapter, so it takes changes the same way. Only what no document says is asked
  again: a store's changed access sends one `Rejudge` for the nodes shown. Deleting a node deletes its subtree; the root cannot be deleted.
- **`closeStore` releases the search index** before answering (the old flaky reopen test).
- rinch's Tree re-renders a row only when its `TreeNodeData` changes: anything a row
  snapshots at render time (context-menu `disabled` states) must be reflected in that data
  (the store row's unrendered label carries the link state).

### Collaboration shape (keep these invariants)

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
  store (`docs/IMAGES_CONTRACT.md`; wave 1 only: blobs do not replicate yet, and an
  encrypted store in the browser takes and shows none). `pimble_crdt::Block` is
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

### Split view (built 2026-10-06, branch `split-view`, not merged)

Contract: `docs/SPLIT_VIEW_CONTRACT.md`. The area beside the explorer is a `Tiling`
(`pimble-app/src/panes.rs`: a binary tree of at most four `PaneId` leaves, with pure
`split`/`close`/`rects`/`dividers`/`drag_ratio` and serde). `pane_view/` renders four pane
slots and three divider slots once and positions them in percent from the tiling; a slot
not in the tiling is `display: none`. Splitting, closing and dragging change styles only.
`AppStore` holds `tiling`, `focused_pane` and `panes: [PaneState; 4]` (`selected`,
`show_editor`, `active_edit`, `pending_anchor`, `restore`); there is no single
`active_edit`. `selected_id` is the tree's selected row and is the focused pane's
`selected`: only `select_in_pane` and `focus_pane` write the pair. A pane takes the focus
on a press in it and on a key in its editor. In the browser rinch-web's editor keeps its
own presses, so there a release in a pane focuses it too, but only when no pane heard the
press (`PRESS_HEARD`): a split button's press focuses the new pane, and its release is
still over the old one. `open_node` opens in the focused pane,
`open_node_in` in a named one ("Open in Split View", a link followed from a pane, which
`AppStore::link_from` carries to `LinkOpen.pane`). There is ONE toolbar, above the panes, for
the focused pane (`toolbar/mod.rs`: `TARGET` follows `focused_pane`; dimmed while that pane has
no document or a read-only one; Joe, 2026-10-08). The keyboard follows the pane focus
(`editor::give_keyboard_to`: the focused pane's editor when it holds a document, no editor
when it holds none; rinch `EditorHandle::blur`).
The layout is `state.json`'s `panes` (`localStorage` `pimble.panes` in the browser), saved
on every change and at the end of a divider drag; at start the tiling comes back at once
and each pane's document when its store opens and `resolveLink` says it is live
(`events::restore_pane_documents`), with nothing said when it is gone. A divider's
press is heard by an element covering its split's whole space with `pointer-events: none`
(the line inside it takes the press), so the drag reads its ratio from the click context's
element bounds on both backends: rinch-web feeds no `bounds_signal`. rinch gives a percent
`Drag`'s `on_end` raw pixels, so the last `on_move` is the drag's answer.

### Boards (built 2026-10-09/10, branch `boards`, not merged)

**Glossary: a canvas in the interface is a board in the code and in storage** (Joe,
2026-10-23, `docs/CANVAS_CONTRACT.md`). Every word a person or the MCP reads says
"canvas"; the `board` node type, `data.board`, `data["board:<id>"]`, `data-board`,
`pimble-board:`, the `pimble-board` crate and Rust identifiers keep "board". There is no
"image node": a picture added in the explorer is a canvas whose first element is the
picture, locked in its own layer, and so is a picture put into text (its atom's
`data-board` is set from the start; Insert Canvas puts in an empty one, `src`
`pimble-board:in-text`). Markdown writes `pimble-blob:...#canvas=<id>`.

Contract: `docs/IMAGE_MARKUP_CONTRACT.md` (decisions at the end; "Built in ..." sections
per wave). Image nodes, whiteboards and markup on pictures in text are one model, a
**board**: a yrs map in a node document's `data` (`data.board` for a board node,
`node_type = "board"`; `data["board:<id>"]` for a picture in text, named by the image
atom's `data-board` attribute, `text_boards::BOARD_ATTR`). Elements in Maps keyed by
id (never moved in Arrays), fractional `order`, layers for organization only, author
stamped from the signed-in account (none when signed out), `markup_visible` shared on
the node. Every canvas is infinite; a board renders as its visible extent trimmed to
visible pixels (a page is optional). `crates/pimble-board`: the document API
(`Board::of_node`/`in_text`, `edit(Stamp, |BoardTxn|)` answering the yrs update to send
through `applyEdit`), `BoardSnapshot`, a tiny-skia renderer, `BoardView` (a raster cache
drawn into incrementally, frames at the surface's size and opaque, as rinch's `paint`
example does), SVG export. The app shows a board in a pane through a rinch
`RenderSurface` with pointer events (pressure, pinch, capture), and pictures in text
through `set_image_source` (`<blob>#board=<id>`) and the `pimble-blob:` /
`pimble-board:` loaders. Pictures do not replicate yet (images waves 2-3), and boards do
not ship across devices until they do (Joe). Never put a Pimble concept into rinch:
propose a general mechanism (Joe, 2026-10-10).

### Explorer tree (waves 1-3 built 2026-10-19, branch `tree`, not merged; rinch `main`)

Contract: `docs/TREE_CONTRACT.md` (decisions answered by Joe 2026-10-19; four waves:
drops, keyboard, multi-select, undo). A move's place is a `pimble_core::Place` (`First`,
`Last`, `After(sibling)`), never an index, everywhere a move is made (`moveNode`,
`transplantNode`, `Tree`, the CLI's `--first`/`--after`, MCP `after`/`first`). rinch's
`Tree` owns the drag (`draggable`, `judge_drop`, `ondropchange`, `ondrop`; rinch #1589,
on `main`): before,
inside or after a row, the depth at the end of a group from the pointer's indent column.
`pimble-app/src/tree_drop.rs` `plan_drop` is the one judgement of a drop; the strip at the
foot of the explorer (`AppStore::drop_hint`) says where it lands, or why not, before the
release. Wave 2 (keyboard, rinch #1601): the Tree moves a cursor and
offers keys to `handle_key` first; `pimble-app/src/tree_keys.rs` binds Pimble's (Enter,
F2, Alt+Shift+arrows through `plan_drop`, new sibling/child, Delete, cut/paste); the
document follows the cursor; creating takes a `Place` too. `start_rename` is the one way a
rename starts. Wave 3 (multi-select, rinch #1598): Ctrl/Shift
clicks and keys select several rows; drops, keyboard moves, Delete, cut/paste and the row
menu act on the selection; several nodes of one store move with the `moveNodes` RPC (all
judged first, one refusal refuses all).

### Document themes (wave 1 built 2026-11-24, not merged)

Contract: `docs/THEMES_CONTRACT.md` (wave 1 in section 13, "Built" at the end). A node
names a theme in `custom["theme"]` (`custom_keys::THEME`, `NodeMetadata::theme`), written
through `SetNodeAppearance` like an icon; the theme in force is the node's or its nearest
ancestor's, looked up and never copied (`themes::resolve`, `pimble_themes::in_force`; a
missing ancestor is fetched once with `GetThemeChain`). With none, a note whose
paragraphs were spaced before themes reads in Document, every other in Default;
`custom["paragraphs"]` is only read now and Edit > "Compact Paragraphs" is gone. A mount
reads as its source does. Each pane's `.pimble-editor__content-wrap` carries the theme
drawn (`themes::pane_drawn`): `--pd-*` custom properties inline and modifier classes,
which `styles/document_theme.css` reads with the look before themes as every fallback,
so Default and Document draw exactly as before. A measure makes the editor a centered
column, never the blocks' margins (rinch writes each text block's indent as an inline
`margin-left`, and a heading's `em` is not the body's); no calc() there mixes in a
percentage (rinch drops it against a pane's width, which it cannot prove definite). Built-ins only so far (Default,
Document, Book, Manuscript, Code, Markdown, Report, Journal, Compact). Fonts: Inter,
Source Serif 4, EB Garamond, JetBrains Mono, Atkinson Hyperlegible in `assets/fonts/`
(OFL), registered with `App::fonts` on the desktop and served as `@font-face` from
`/app/fonts/` in the browser. A row's "Theme..." (beside "Appearance..."), Node >
"Theme..." in the menu bar (the Node menu holds what acts on the selected node: New,
Discuss, Appearance, Theme, Cut, Copy, Paste, Delete; docs/MENUS_CONTRACT.md section 11),
the Properties panel's Theme line and the Appearance picker's Theme row open the picker: the themes on the left,
a live preview on the right of the node's own text in the theme under the pointer
(`themes::preview` reads the editor's blocks, `app/theme_preview.rs` draws them in a wrap
of its own so the same rules apply). Theme nodes, app themes, shares and MCP are waves 2
to 5.

### Tree appearance (done 2026-09-15)

A node's custom icon and colour live in `metadata.custom` under
`pimble_core::custom_keys::{ICON, COLOR}` (`NodeMetadata::icon/color/set_icon/set_color`):
a Tabler icon name and a `#rrggbb`, replicated with the store like any metadata and
written through `Pimble::edit` as an `applyEdit` of the keys it names (`BackendCommand::SetNodeAppearance`). The app's
`appearance.rs` holds the picker's curated icon table and palette; `icon_by_name` resolves
any Tabler icon (`ALL_ICONS`), and the picker's search box (`icons_matching`) offers all
of them, rendered through the `IconGlyph` component so a reactive `for` can draw icons.
A store row takes its root node's icon and colour (`register_opened_store` fetches the
root; the store row's menu has "Appearance..." too). Rows snapshot icon and colour at
render time, so the row's `TreeNodeData` label carries them (with the paste flag) and
`NodeLoaded` bumps the tree when they change. `display_color` lifts a dark stored colour
on the dark theme and caps a light one on the light theme, at render time and reactively
on `AppStore::dark_mode`; the stored value is never altered. "Appearance..." opens the
picker (every click applies at once; tags left it for the Properties panel, docs/PROPERTIES_CONTRACT.md). A background color
(`custom_keys::BACKGROUND`, "Background" in the picker beside "Text", docs/IMPORT_CONTRACT.md "Background colors")
tints the whole row behind its text, a band the label draws over the
`position: relative` row. Tags are
not shown in the tree. The Scrivener importer maps a binder item's label to colour plus a
tag with the label's name, and its `IconFileName` to an icon where one matches. View >
"Toggle Dark Mode" switches the theme at runtime (`rinch::update_theme`, the editor's
`set_dark_mode`, `state.json` `dark_mode`); the app stylesheet uses only rinch's semantic
colour variables, never the dark palette directly, so both schemes work.

### Cloud, phase 1 (done and deployed 2026-09-15)

Contract: `docs/CLOUD_CONTRACT.md`; operations: `docs/DEPLOY.md`. Everything server-side
runs on jkbase (`~/dev/jkbase`, Joe's own platform; read it, never edit it) as one project
`pimble` on one origin, `https://pimble.app` (the platform subdomain `pimble.jkbase.app`
works too): `site/` at `/` (a named `[sites.site]`; jkbase ignores `[hosting]` once any
`[sites.*]` exists), `web/` at `/app/`, `crates/pimble-cloud` at `/api/*`, and `pimble-cli
server` at `/rpc`, all declared in `jkbase.toml`. Deploy with `git push jkbase` (the
remote's refspec targets the platform's `main`); the root and `web/` lock files must pin
the same `wasm-bindgen` (the trunk buildpack reads the root lock); the hosted server
target takes about 12 minutes to build.

- **Identity.** A user is a UUID `sub` with an argon2id password in the accounts service's
  managed RhypeDB (`crates/pimble-cloud/schema.rhype`). A grant is `(user, store, role)`,
  role `owner | editor | reader`; a store always keeps at least one owner. A token is an
  EdDSA JWT minted by jkbase-Auth (`https://auth.jkbase.app/v1/projects/pimble`) or, in
  development, by the service's own Ed25519 key; `aud` is `pimble` and the custom claims
  carry `email` and `stores: { <store id>: <role> }`. Tokens live an hour, so Pimble servers
  hold no account state: they verify against a JWKS and read grants from the token.
- **pimble-server.** `AuthMiddleware` resolves a `Principal` per connection (`Service` for
  the static token or a tokenless loopback server; `User { sub, email, grants }` for a JWT)
  and attaches it to the request extensions; every store-scoped RPC declares
  `with_extensions` in `pimble-rpc` and calls `authorize(principal, store_id, Read|Write)`
  first. Readers read, editors and owners write, anything touching a mount authorizes
  against the source store too, `listStores` and `search` filter to readable stores, and
  store lifecycle RPCs (`createStore`, `openStore`, `closeStore`, `addRemoteStore`,
  `listRemoteStores`, `setStoreSync`, `removeReplica`) are `Service`-only. Denied is
  JSON-RPC `-32004`. Credentials arrive as `Authorization: Bearer`, `X-Api-Key`, or the
  `access_token` query parameter (a browser WebSocket cannot set headers). An origin
  allowlist (`--allow-origin` / `PIMBLE_ALLOW_ORIGINS`) admits browsers; the embedded app
  server sets none and refuses every `Origin` as before. `pimble-cli server` takes
  `--jwks`, `--issuer`, `--allow-origin`, `--stores-dir` (opens every `*.pimble` in it) and
  env fallbacks for every flag (`PIMBLE_ADDR`, `PIMBLE_SERVER_TOKEN`, `PIMBLE_JWKS_URL`,
  `PIMBLE_JWT_ISSUER`, `PIMBLE_ALLOW_ORIGINS`, `PIMBLE_STORES_DIR`).
- **pimble-cloud.** axum under `/api/v1`: signup, login, logout, me, token, stores (create
  goes through `createStore` on the hosted server with the static token), members,
  releases (GitHub, cached), `.well-known/jwks.json`, health. Sessions are opaque 30-day
  tokens hashed at rest, sent as the `pimble_session` cookie or a bearer header. Tests run
  against a real `rhypedb-server` process (`~/dev/rhypedb/target/debug/rhypedb-server`) and
  skip when it is absent.
- **App split.** `pimble-app` is a library: UI, state, events, editor wiring,
  `protocol/` (`BackendCommand`/`BackendEvent`), `commands/` (the adapter onto
  `pimble_api::Pimble`, shared by both backends: `api_command` for every read and write of
  a store, `host_command` for the server operator's RPCs, `change_events` for what the API
  hears (the update for the views, the change, and `Shown` for the tree); docs/API_CONTRACT.md wave 5), `rinch_editor.rs` (the editor types from whichever rinch backend is
  in play). The embedded server, tokio thread and persistence are behind the default
  `native` feature; the `web` feature takes `rinch-web`'s collaboration adapter. rinch is
  declared in `crates/pimble-app/Cargo.toml` with default features off, not in the root
  workspace. `--no-default-features` alone means "the UI library"; the keyword-only desktop
  build is `--no-default-features --features native`.
- **web/** is its own cargo workspace (`pimble-web`, trunk, `public_url = "/app/"`, with
  `worker/` building `crates/pimble-worker`). Since wave 5 of docs/ONE_CODEBASE_CONTRACT.md
  the browser has one path: the same Pimble server the desktop embeds runs in a dedicated
  worker of the leader tab (`web/hub.js`), keeps the account's keys (wrapped by a
  remembered device key) and this browser's replicas (in OPFS, sealed; or in memory), and
  syncs them through
  the same vault and plain links; the page reaches it over a `MessagePort` through
  `pimble_api::Pimble` and `pimble_app::commands` (`web/src/worker_mode/`). Sign-in and the
  account page are that server's RPCs; signup and recovery are pages that call the accounts
  service directly. `scripts/check-one-path.sh` (run by CI) fails if a second path (a
  vault client, a `Backend` of the page's own, `server=old`) comes back. Check it with
  `cargo check --workspace --target wasm32-unknown-unknown` in `web/` (CI does). All three
  `Cargo.lock`s (the root, `web/`, `plugins/`) must pin the same rinch revision (`cd web &&
  cargo update -p rinch --precise <sha>` alongside the root update, the same in `plugins/`;
  CI checks it).
- **Site and CI.** `site/` is static HTML/CSS/JS. `.github/workflows/ci.yml` checks and
  tests; `release.yml` builds Linux and Windows packages on a `v*` tag and attaches them
  to a GitHub release, which the download page reads through `/api/v1/releases`.
- **Email verification (done 2026-09-15):** signup creates an unverified user and mails a
  24-hour link through Resend (`m.pimble.app`; `LogMailer` logs the link when no key is
  set); login refuses unverified accounts with `email_unverified`; resend is limited to one
  per address per minute, counting signup's own send.

### Cloud, phase 2a: end-to-end encryption (code done 2026-09-16, deploy pending)

Contract: `docs/CRYPTO_CONTRACT.md` (status header lists the decisions and the open
store-name question). Pimble Cloud holds ciphertext only.

- **`pimble-crypto`** (native and wasm): Argon2id (32 MiB, 3 passes) split by HKDF into
  `auth_key` (sent as the password; the server hashes it again) and `kek`; X25519 and
  Ed25519 account keys wrapped under the password KEK and a recovery-code KEK; signed
  sealed-box `KeyEnvelope`s; the `PB` blob layout over XChaCha20-Poly1305 with
  `"{store_id}/{doc_id}"` as associated data; `verify_envelope` for servers.
- **Vault stores** (`Store.kind = vault`): no node documents, tree or index on the
  server; per document an append-only log plus a snapshot under `<store>/vault/{doc}/`;
  RPCs `vaultAppend/Fetch/Snapshot/ListDocs` (reader/editor), `VaultAppended`
  notifications carry the blob; a snapshot deletes every log entry at or below its
  number, so it may only be stamped with `VaultCursor::applied_through` (every entry up
  to it applied locally, never "my latest append"), its request says so
  (`covers_prefix`; one without it is acknowledged and ignored), and a snapshot not newer
  than the held one changes nothing; every other store-scoped RPC answers `-32005`; `createStore`
  takes `kind` and a chosen `store_id`. Limits: 4 MiB per blob, 64 MiB per log before
  `-32006 snapshot_required`.
- **Accounts service**: users carry kdf parameters, public keys and the wrapped key blobs;
  `GET /kdf` (HMAC decoy for unknown emails), signup and login with `auth_key`,
  `GET /me/keys`, `GET /users/lookup`, `POST /stores { name, kind, store_id? }`,
  `GET`/`PUT /stores/{id}/keys` with ownership rules and signature checks. The account
  pages live in the web app (`/app/signup`, `/app/login`, `/app/account`); the site's
  pages redirect there.
- **Desktop**: `AuthMethod::CloudSession` mints a JWT before every connect; `keys.json`
  (0600) holds the unwrapped account and store keys; Service-only RPCs `cloudSignIn/
  SignOut/Status/HostStore/ListHostedStores/AddHostedStore`; `VaultLink` (mode `vault` in
  `sync.json`, per-document `last_seq`) pulls, decrypts and applies blobs, encrypts and
  appends local updates, drops echoes by seq, snapshots every 200 appends; it keeps its
  local-change subscription across disconnects and records in the store's `sync-state.json` (`vault` section, in `<data dir>/pimble/stores/<store id>/`; docs/ONE_CODEBASE_CONTRACT.md wave 0)
  what the remote is known to hold (a state vector per document, advanced only by
  updates that continue from it) plus the documents that changed while it was down, and
  every reconnect pushes what the remote lacks (the hosted twin is ciphertext and cannot
  answer with a state vector; before 2026-09-17 an edit made while the link was down was
  never sent, and every later edit from that device sat pending on every other one);
  `Store.sync_mode`/`GetStoreSyncResponse.sync_mode` tell the app it is encrypted. CLI
  `cloud-*` commands. The desktop sign-in UI is not built yet.
- **Web app**: the browser's own server (above, `web/`) holds the account's keys and runs
  the same `VaultLink` as the desktop; the page's vault client of phase 2a (keys in the
  page, its own decrypted `Tree`, a `Router` between it and the hosted server) was removed
  in wave 5 of docs/ONE_CODEBASE_CONTRACT.md. The explorer's `+` creates an encrypted store
  on that server and hosts it (`cloudHostStore`); menus are data in
  `crates/pimble-app/src/menus.rs` and the browser mounts them through
  `rinch_web::mount_into_with_menu_bar`.
- **Verified by the PM** in a browser through trunk's proxies against the real stack:
  signup with the recovery code, verification, unlock, an encrypted store, a node typed in
  one tab, only `PB` ciphertext on the hosted disk (no typed words, title or store name in
  the vault), a second tab decrypting and receiving edits live.
- **Phase 2b, sharing**: a first cut (a share as a mirror store the owner's devices
  projected) was built on `cloud/phase-2b` and rejected on 2026-09-17 because recipients
  could not co-author the tree. That branch is a record and is never merged. What replaced
  it is the next section.

### Sharing on node documents (built and verified locally 2026-09-21, not merged or deployed)

Contract: `docs/NODE_DOCUMENT_CONTRACT.md` section 5. How to run it all on one machine:
`scripts/local-stack/README.md`.

- **A share is a scoped grant** `(user, store, root node, role)` on the owner's hosted
  store; there is no second store and no copy. The token carries a role per shared root
  (`stores: { S: { roots: { "<node>": "editor" } } }`; a whole-store grant stays
  `"editor"`), which `pimble-server` reads as `Grant::{Whole, Scoped}`. A share has a name
  of its own (the accounts service stores it); a member never learns the owner's name for
  the store: the hosted server's `listStores` answers a scoped principal "Shared with you",
  and a member's replica is named after the share ("Shared by <owner>" for several).
- **Scope sets**: which documents a root reaches. A plain store computes them from its
  tree; a vault store (ciphertext) keeps `<store>/scopes.json`, published by the owner's
  devices (`setScope`) and extended by the server when a scoped member creates a document
  naming a parent it may write. `Reach` in `handler/reach.rs` is the one place scoped reads,
  writes and notification delivery are judged.
- **Keys**: every document has a data key, stored beside it wrapped under each scope key
  that may read it (`WrappedDek`, `vaultSetDocKeys`, `VaultFetchResponse.keys`). A new
  document's wraps ride its first `vaultAppend` and are stored with it under one lock.
  Resolution order: the cached data key, the document's wraps opened with a held scope
  key, then a scope key directly (blobs from before data keys). `ShareMarker` in
  `custom["share"]` names a share's key on its root node.
- **The owner's side** (`crates/pimble-server/src/share.rs`, riding the vault link's
  task): wrap data keys as nodes enter a share, publish scope sets, hand each member the
  share's key (a sweep at connect, every 60 s and after an invite). None of it is in the
  path of anyone's edit: two members co-author the tree with every owner device off.
- **A member's desktop** holds a partial replica (`manifest.scope_roots`, `Store.roots`,
  `Store.shared_by`, `Store.access`, `sync.json`'s `read_only_roots`), repaired per scope
  root. The link reads the grant at every connect (`refresh_grant`) and asks again every
  two minutes (`grant_shape`); a changed role, another share or a removal makes it connect
  again with a fresh token. A root the account no longer holds leaves the explorer with a
  one-line notice (`manifest.ended_roots`, `Store.ended_roots`, `SharesEnded`; Joe,
  2026-09-21): nothing is deleted from disk until the replica is removed, it takes no
  edits and search skips it, and a replica whose every share ended stays as a row that
  says `no longer shared` and offers "Remove Replica...". Refusals are whole sentences: "You can read this, not change it."
  (`StoreAccess::READ_ONLY_REFUSAL`), "no grant for this document".
- **Nothing is hosted as a side effect**: `cloudShareNode` on a store that is neither
  hosted nor relayed answers "Sharing needs this store hosted on Pimble Cloud or shared
  from this computer."
- **The relay tier** (`docs/RELAY_CONTRACT.md`; built and verified headless, in the
  desktop app and in the browser, 2026-09-21): `cloudRelayStore` shares an unhosted store from the
  computer it lives on. The owner's server runs a second Pimble server in its own process,
  the relay face (`relay_face.rs`: JWT mode, loopback, the store's encrypted twin under
  `<data dir>/pimble/relay/`), kept in step by an ordinary vault link (`sync.json` mode
  `relay`) with share upkeep riding it, and a tunnel (`relay_tunnel.rs`) to the accounts
  service's `/api/v1/relay`, which pipes members' connections and stores nothing. The
  accounts service records the store as `tier: "relay"` with an empty name; `/token` names
  each relayed store's endpoint in `stores`, each with a token that names that store alone,
  the only kind the relay takes (Joe, 2026-09-21: it is handed to the owner's machine).
  `Store.relay` says which end a device is; a member whose owner is off is plain `Offline`,
  and `GetStoreSyncResponse.owner_offline` says so only when the relay did. The Share
  dialog on an unhosted store offers both ways and chooses neither; the owner's row reads
  `shared from here`, a member's `owner offline`; the browser's server keeps a relayed
  store as a replica like the desktop's, says `owner offline` the same way and keeps it
  editable (docs/ONE_CODEBASE_CONTRACT.md, wave 5 part 1).
- **Known limits**, all in the contract or `docs/NEXT_SESSION.md`: a scoped editor can move
  a node out of the share by setting its `parent_id`; no data-key rotation when a node or
  a member leaves; a removed member's connection lives until its token expires if their
  client does not ask; the hosted manifest still holds the store's name in the clear.

### Moves that leave a share (built 2026-09-22, not merged or deployed)

Contract: `docs/MOVE_CONTRACT.md` (Joe, 2026-09-21: moving a node out of a share counts as
an undoable delete there). **Inside one share a move is a move; a move that would take a
node out of a share is a delete there and a new node where it lands**, and a move between
stores is always that. `Tree::move_or_transplant` is what every caller moves with
(`moveNode` answers the id the node has now and the shares it left; `transplantNode` moves
between stores; `Tree::take_cutting`/`plant` are its halves); content travels as a fresh
projection (its own yrs history, nothing deleted). `listDeleted` and View > "Recently
Deleted..." (both apps) show the top-most tombstones and the nodes no list names, each
with "Put Back" (`undeleteNode`, or a `moveNode` under the scope root, which judges only
the node and the new parent when no list names it). The drag between stores works in both
apps; the web refuses a transplant between an encrypted store and a plain one with a
sentence. A published scope set only grows (the owner's upkeep publishes the union of
what the hosted server holds and what the root reaches), so a tombstone stays reachable
by every member. **Repair**: every placement writes `placed_under` with `parent_id` in
one transaction; a `parent_id` that agrees with it, or whose named parent's list names the
node, is honoured everywhere; only a `parent_id` written on its own, whose parent does not
list the node, is judged (a share's list that still names it wins, and the judgement
writes a placement, so it is final). That bound is what keeps repair convergent: the
first cut judged every `parent_id` by the lists and two devices rewrote each other's
rewrites for ever (found by the randomized test once it could replay a seed; 600 seeds
now converge, `PIMBLE_CONVERGENCE_SEEDS=1,5 cargo test --release -p pimble-crdt
three_replicas_converge`). Known limits: on a member's replica holding two scopes,
repair groups documents per scope by `parent_id`, so a tampered `parent_id` into the other
scope is completed there rather than corrected (a member can only reach shares they
already write; the owner's devices hold the whole picture); a client that writes
`placed_under` or the destination's list too gets its move completed (the accepted
residual: the node stays in scope, members put it back).

### Desktop account UI (done 2026-09-16)

Contract: `docs/DESKTOP_ACCOUNT_CONTRACT.md`. `native` only; the browser keeps its own
pages. An "Account" menu (between File and Edit) holds "Account..." and "Add Hosted
Store...". The Account modal has two faces: the sign-in form (service URL defaulting to
`https://pimble.app`, email, password) and, once signed in, the email, the URL and
"Sign Out"; a sign-in survives an app restart because the embedded server's keystore
(`<config dir>/pimble/keys.json`) holds the session, and the app sends `CloudStatus` on
every `Connected`. The status bar shows "Signed in as <email>" (click opens the modal).
A store row's menu has "Host on Pimble Cloud..." (disabled for a linked store, a replica
or a vault-kind store; opens the Account modal with a hint when nothing is signed in) with
a confirmation that names the store and the account. "Add Hosted Store..." lists the
account's vault stores not open here and adds one as a replica (`StoreOpened`, like
`addRemoteStore`). Every cloud command answers with an event naming its operation
(`CloudStatusChanged`, `CloudError { op }`, `CloudHostedStoresListed`, `CloudStoreHosted`),
never the generic `Error`. `StoreSyncChanged` carries the server's `sync_mode`, written
into the store's `Store` signal; the badge reads it: `encrypted · synced` for a vault
link, `synced` for a plain one. Two server fixes came out of verifying it: adopting an
implicitly opened store (`adopt_newly_opened`, drained by the next `getChildren`) now
starts the link `sync.json` describes instead of always a plain one, `ensure_link_started`
refuses a store that has a vault link, and a vault replica's manifest root is rewritten
from the store document once the tree is pulled (`adopt_document_root`, also at
vault-link start), so a reopened replica no longer reports a placeholder root.

## Key Files

- `docs/RESTART_PLAN.md` - vision, diagnosis, decisions, ordered plan
- `docs/ARCHITECTURE.md` - the architecture, including mounts
- `crates/pimble-core/src/node.rs` - Node, NodeId, NodeLink, MountRef
- `docs/NODE_DOCUMENT_CONTRACT.md` - node documents and sharing on them
- `crates/pimble-crdt/src/node_doc.rs`, `tree.rs` - NodeDoc (one node's document) and Tree
- `crates/pimble-server/src/share.rs`, `vault_link/` - the owner's side of a share; the encrypted link (`mod.rs` its loop, `connection.rs`, `reconcile.rs` the catch-up at connect, `outbound.rs`, `inbound.rs`, `progress.rs` what the remote is known to hold, `reports.rs`, `out_of_step.rs`, `share_session.rs`), keys, grants
- `crates/pimble-server/tests/common/mod.rs` - the sharing test harness (`share/`, `share_upkeep.rs`): stub accounts service, hosted server, cuttable relay, fixture
- `docs/RELAY_CONTRACT.md`, `crates/pimble-server/src/relay_face.rs`, `relay_tunnel.rs`, `crates/pimble-cloud/src/relay.rs` - sharing from an unhosted store
- `scripts/local-stack/` - the whole stack on one machine, and the sharing walk-through
- `docs/MCP_CONTRACT.md`, `crates/pimble-mcp/`, `scripts/mcp/` - the MCP server, its tools, and driving it over stdio; `crates/pimble-server/src/mcp_http.rs` - who reaches `/mcp` (loopback `Host`, no `Origin`, an agent's key)
- `crates/pimble-crdt/src/markdown.rs` - Markdown in and out of a node's content, and the edits that touch only the blocks they name
- `crates/pimble-server/src/local.rs` - how every local client finds, joins or starts the server; the open-store list
- `scripts/perf/` - profiling the desktop app: an isolated app on a store copy, a driver for rinch's debug port, per-thread CPU, and a patch that logs every DOM write
- `crates/pimble-store/src/local.rs` - LocalStore
- `crates/pimble-rpc/src/methods.rs` - RPC API trait
- `crates/pimble-server/src/handler.rs`, `handler/` - `RpcHandler`; `handler/api.rs` is the RPC trait, each method handing its request to the module under `handler/` that answers it
- `crates/pimble-app/src/app/` - the UI tree: `mod.rs` (`build_view`), `explorer.rs`, `tree_row.rs`, `explorer_menu.rs` (the tree, rename, drag-and-drop, the row menu), `shell.rs` (the page and status bar), `search.rs`, and the dialogs (`store_modals.rs`, `share_modal.rs`, `hosting.rs`, `account.rs`, ...)
- `crates/pimble-app/src/editor.rs` - the editor of each pane + collaboration wiring
- `docs/SPLIT_VIEW_CONTRACT.md`, `crates/pimble-app/src/panes.rs`, `pane_view/` - the split view: the tiling model, and the pane and divider slots
- `crates/pimble-app/src/protocol/` - `BackendCommand` (`commands.rs`), `BackendEvent` (`events.rs`), `Asked`/`CloudOp` (`asked.rs`); `commands/` - the adapter onto `pimble_api::Pimble`, shared by desktop and web; `doc_session.rs` - the one plumbing for views of a document
- `crates/pimble-app/src/backend.rs` - desktop background thread, the API over RPC, and `Local` (the connection: join or start the embedded server, reconnect) (`native` only)
- `crates/pimble-server/src/auth.rs`, `jwt.rs`, `principal.rs` - HTTP-edge auth, JWT verification, `Principal` and `authorize`
- `crates/pimble-cloud/src/routes/` - the accounts API; `schema.rhype` - its RhypeDB schema
- `web/src/worker_mode/` - the browser's side of its own server: the hub (`web/hub.js`), the backend over the `MessagePort`, sign-in and the account page; `crates/pimble-worker` - the server's worker entry
- `jkbase.toml`, `docs/DEPLOY.md` - deployment
- `crates/pimble-app/src/events/` - `BackendEvent` -> UI state: `mod.rs` dispatches, a module per concern (`connection`, `stores`, `nodes`, `sync`, `cloud`, `view`, `links`)
- `docs/IMAGE_MARKUP_CONTRACT.md`, `crates/pimble-board/`, `crates/pimble-app/src/boards.rs`, `boards/`, `text_boards.rs` - boards: image nodes, whiteboards, markup on pictures in text
- `docs/THEMES_CONTRACT.md`, `crates/pimble-themes/`, `crates/pimble-app/src/themes/`, `styles/document_theme.css` - document themes: tokens, resolution, drawing per pane, the picker
- `crates/pimble-app/src/appearance.rs` - tree icon and colour choices, name lookup, dark-theme legibility
- `docs/PROPERTIES_CONTRACT.md`, `crates/pimble-app/src/properties/` - the Properties panel: the focused pane's node's tags, fields and place (View > Properties, Alt+Enter); `mod.rs` draws the panel, `tags.rs`, `fields.rs`, `place.rs` and `references.rs` its sections

## Build & Run

```bash
cargo check --workspace
cargo build -p pimble-app --release
cargo run -p pimble-app --release          # starts the embedded server itself
cd web && trunk build --release            # the browser build, dist/ (cargo install trunk once)
```

The full local stack (accounts service, a `pimble-cli server` in JWT mode, the site and
the web app) is described in `web/README.md` and `docs/DEPLOY.md`.

The app has the rinch `debug` feature compiled in, so the rinch MCP tools (`list_apps`,
`connect`, `screenshot`, `dom_tree`, `click`, `type_text`) and `scripts/perf/rd.py` can
drive a running instance started with `RINCH_DEBUG=1` (rinch #2481: off otherwise, and
the discovery file's per-session token is required).

## Dependencies

- `rinch` (git main), declared in `crates/pimble-app/Cargo.toml`: default features off, `native` adds `desktop, gpu, file-dialogs, clipboard, debug, collaboration`, `web` adds `rinch-web` with `collaboration`. The desktop renders on the GPU (vello over wgpu): the CPU renderer repaints the whole window after every layout change, about 100 ms a frame at 4K. rinch carries its own wgpu and winit (rinch `main` 57bc511d+, #1960/#1965), so Pimble has no `[patch.crates-io]` block; name wgpu or vello types through `rinch::wgpu` / `rinch::vello`, never as Pimble's own dependencies. The software renderer is in the same binary: `pimble --cpu` (or `--renderer cpu`, or `RINCH_RENDERER=cpu`) presents with it, and when the GPU will not start the window falls back to it with a warning in the log (rinch `App::renderer`, `Renderer::Auto`; `--renderer gpu` panics instead).
- `rinch-editor-core` (git main)
- `yrs` 0.28 for both CRDT documents; `rinch-editor-collab` (git main) wraps it for node
  content's rich-text schema, the store document uses `yrs` directly (Maps and Arrays)
- `jsonrpsee` 0.24
- `rhypedb-engine`/`-schema`/`-query`/`-embed` (git master) for `pimble-search`; `semantic` turns on the code paths, `onnx-download` or `onnx-dynamic` picks the ONNX link mode

## CI

Work lands on `develop`; `master` is what ships (`~/.claude/rules/batched-ci.md`). GitHub's
default branch is `develop`, so pull requests and new worktrees start from it.
`.github/workflows/ci.yml` has four jobs, `cargo check` (the workspace with all targets,
the plugin index tool, the plugins workspace in wasm, the one rinch pin in all three locks,
the one-path check, the test-scope script's own tests), `cargo check (web, wasm)` (the
browser workspace, checked and tested in wasm), `cargo test`
(`--release`, against a built rhypedb-server and the pimble-cloud binary) and
`cargo test (windows)` (the tests of `pimble-host`, the disk layer, on Windows: the only
tests that run there).

| Tier | When | What runs | Time |
| --- | --- | --- | --- |
| Per PR | a pull request into `develop` | all four jobs; `cargo test` only for the crates the PR changes and every crate depending on them (`scripts/ci/test_scope.py`; a file outside every crate, such as `Cargo.lock`, `assets/` or a workflow, runs the whole workspace; docs, `site/` and `web/` run none) | minutes for most PRs |
| Per landing | every push to `develop`, and a pull request into `master` | all four jobs, `cargo test --workspace --release`, then the `landing` commit status, green only when all four passed; a newer push cancels a run still going | about 25-40 minutes |
| Per release | a `v*` tag on `master` | `release.yml`: the Linux and Windows packages and the signed plugin library, then the GitHub release | about 15 minutes |

- **Landing.** Branch from `develop`, open a pull request into it, have it reviewed
  (`~/.claude/rules/git-autonomy.md`), and merge it when the per-PR tier is green. The
  author's CI watch ends at that merge. Before merging, run locally what CI does not:
  `cargo check`, and the tests of what you changed (`rust-test-cadence.md`); never the
  whole suite.
- **Watching `develop` and promoting** belong to the master session. Promotion
  fast-forwards `master` to a `develop` commit whose landing run passed:
  `git push origin <sha>:master` (it fails unless it is a fast-forward, and branch
  protection refuses a commit without a passing `landing` commit status from GitHub
  Actions, which only a full run posts (a push to `develop`, a pull request into
  `master`, or a manual dispatch of CI): a pull request into `develop` reports `cargo test` for
  its scoped tests, so that name proves nothing about the whole suite). Promote
  whenever `develop` is green and has something worth shipping, and always before a
  release.
- **A red `develop` stops the line.** Find the merge that broke it, revert it at once
  through a pull request (`git revert -m 1 <merge>`), and send the failure to its author,
  who fixes it in a new pull request. No fixing forward while others merge on top.
- **An urgent fix for what is live** goes through `develop` and promotion too. If `develop`
  cannot be promoted in time, open the pull request against `master` (it runs the landing
  tier itself), merge it when green, then merge `master` back into `develop`.
- **A release** is a version bump landed and promoted like any change, then the tag and
  the deploy from `master` (`docs/DEPLOY.md`, "A desktop release with every version").
