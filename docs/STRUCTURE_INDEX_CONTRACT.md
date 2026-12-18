# Structure index contract: Step 1 of the efficiency plan

Status: drafted 2026-12-07 from `docs/EFFICIENCY_STUDY.md` (PR #14), whose plan Joe approved
on 2026-12-07 (decisions D1–D7, the study's Part 3). This is the contract for **Step 1**:
a derived structure index on the server, every reader that only needs structure moved onto
it, and the client API holding index entries instead of documents. It changes no storage
and no residency: the server still decodes and holds every document of an open store
(that is Step 2). Line numbers are at `develop` `cf41328`.

What Step 1 is for, in the study's numbers:
- the app's second copy of every document (about 288 MB on Joe's three stores) goes, and so
  does each `pimble-mcp`'s copy (265 MB anon seen in one);
- a listing stops encoding and shipping whole documents (opening the folder that holds
  Personal `edabbfd5` ships 6.5 MB of base64 to draw one row);
- the vault link stops encoding a diff of every document at connect just to find it owes
  nothing.

## In brief: the structure index as built (Step 1 of docs/EFFICIENCY_STUDY.md, waves 0-5) (moved from `CLAUDE.md` 2026-12-17)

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


## 1. The rule this keeps

**The index is derived and read-only.** It is a function of the node documents a `Tree`
holds and nothing else. It is never written into a document, never sent as an edit, never
edited on its own, and never persisted (D2: rebuilt at every open). Every write still goes
to a node document, through `applyEdit` or a structural RPC, exactly as today ("One way to
write node content", CLAUDE.md). Nothing reads the index to decide what to write into
another person's document except repair, which already reads the same values from the
documents and must keep reading exactly those values (section 5).

That keeps it inside "Everything is co-editable": the index is a read-only view like the
search index, not a projection, a mirror or a copy that someone keeps in step. If any wave
finds it needs to write a value derived from the index into a document, it stops and asks
Joe; that would be the design the rule rules out (D4 is the case in point: hashtags are
index data only, never stored keys).

## 2. The index's exact shape

### 2.1 The server form: `pimble_crdt::index`

A new module `crates/pimble-crdt/src/index.rs` (a directory if it passes 500 lines):

```rust
/// One held document's structure: everything any reader other than content
/// readers needs, derived from that one document alone.
pub struct Entry {
    /// The `node` root as values (`NodeDoc::stored_fields`), with `text_tags`
    /// filled from the content (`hashtags::tags_in`, the one derivation).
    /// `None` while the document's `node` root has not arrived: the document
    /// is held but not initialized, which repair treats as "held, unknown".
    pub fields: Option<NodeFields>,
    /// The children list as stored (`NodeDoc::raw_children`): order kept,
    /// repeats kept, an entry that does not parse as an id kept as `None`.
    pub raw_children: Vec<Option<NodeId>>,
    /// The ids the list's own document says left it (`LEFT_PREFIX` keys,
    /// `NodeDoc::left_children`), sorted.
    pub left: BTreeSet<NodeId>,
    /// The first non-empty line of the text, trimmed, cut at
    /// `plan::LABEL_CHARS + 1` characters (enough for `display_label` to
    /// decide the ellipsis exactly). Empty for a node with no text.
    pub first_line: String,
    /// Which kinds of plugin data the `data` root holds, read from its keys
    /// only: `board`, `board:<id>`, `sheet`, `sheet:<id>`, ... (`DataKinds`
    /// is a small bit set: tables, boards, discussion, metanode settings).
    pub data_kinds: DataKinds,
    /// `NodeDoc::state_vector`, encoded.
    pub state_vector: Vec<u8>,
    /// When the document part of this entry last changed (`STRUCTURE_INDEX_FRESHNESS.md`).
    /// Not derived from the document: the index stamps it.
    pub version: EntryVersion,
}

/// A point in one open store's history. `epoch` is drawn at random when the
/// index is built (every open, D2; redrawn if it equals the last open's in
/// this process); `seq` is the index's own counter.
pub struct EntryVersion { pub epoch: u64, pub seq: u64 }

pub struct StructureIndex {
    entries: HashMap<NodeId, Entry>,
    epoch: u64,
    /// The last `seq` taken. Starts at 0 at every open.
    seq: u64,
}
```

**The counter.** `seq` is one counter per open store, and it is taken (advanced by one) for
two kinds of change, each under the store manager's write lock:

1. **A document part changed.** A refresh that changes any part of an entry a client sees
   (everything in `NodeEntry` below except the judgement) takes a `seq` and stamps the
   entry's `version` with it. A refresh that changes only the state vector, or nothing,
   keeps the stamp.
2. **A judgement input changed** (`StructureIndex::judgement_changed() -> EntryVersion`):
   anything a per-principal judgement reads that is not a node document. On a server
   holding a replica that is how the store is held: `sync.json`'s `access`,
   `read_only_roots` and `comment_roots` (a store with no `sync.json` reads as `Full` with
   none, so deleting it is a change too), and the manifest's scope roots and ended roots.
   An attachment linking or unlinking changes its host's count, but that is the
   attachment's own document changing, so kind 1 already takes the `seq`.

   **Every write of a judgement input goes through `judgement_changed` under the write
   lock.** The four `StoreManager` methods that write them, `write_sync_config`,
   `clear_sync_config` (`pimble-store/src/manager.rs:529,534`), `add_scope_root` and
   `set_ended_roots` (`manager.rs:484,479`), take `&mut self` and call `judgement_changed`
   themselves when what they write differs from what is held, in the same critical
   section; nothing else writes `sync.json` or the manifest's roots. A `seq` taken for a
   write that changed nothing is harmless, but one skipped for a write that changed an
   input breaks freshness rule 4: `setStoreSync` re-links a read-only replica as `Full`, a
   `Rejudge` answer (`Full`, `as_of` N) arrives, then a stale `getEntries` read before the
   write (`Read`, `as_of` N), and rule 4 lets the stale one replace the fresh one. Today
   every writer below holds the manager's read lock, or none of the judgement's; wave 3
   moves each under the write lock. The writers, from `crates/pimble-server/src/`:

   | Writer | Input written |
   | --- | --- |
   | `grant.rs:147` (`grant::refresh`, nothing held any more: down to `Read`) | `access` |
   | `grant.rs:195` (`grant::refresh`, the grant changed) | `access`, `read_only_roots`, `comment_roots` |
   | `grant.rs:171` (`grant::refresh`, a share granted since) | scope roots |
   | `grant.rs:240` (`record_ended_roots`) | ended roots |
   | `handler.rs:2374` (`link_hosted_store`) | `access`, `read_only_roots`, `comment_roots` |
   | `handler.rs:2652` (`create_replica_from`, a new replica's first link) | `access` (`Full`), no roots |
   | `handler.rs:5908` (`setStoreSync` linking: `Full`, no roots) | `access`, `read_only_roots`, `comment_roots` |
   | `handler.rs:5928` (`setStoreSync` unlinking: `sync.json` deleted) | all three, back to `Full` with none |
   | `handler/hosted_plain.rs:131` (a plain hosted store linked) | `access`, `read_only_roots`, `comment_roots` |
   | `handler/hosted_plain.rs:53,59` (a plain hosted store's roots added again) | scope roots, ended roots |
   | `handler/hosted.rs:100,106` (a hosted store's roots added again) | scope roots, ended roots |
   | `relay_face.rs:510` (`cloudRelayStore`) | `access`, `read_only_roots`, `comment_roots` |
   | `relay_face.rs:601` (relaying stopped: `sync.json` deleted) | all three, back to `Full` with none |

   Two `sync.json` writers copy every judgement input unchanged and write only link
   bookkeeping: `sync_link/mod.rs:225` (`last_sync`) and `vault_link/connection.rs:142` (`via_relay`
   and the URL); they take no `seq`. A replica created with its roots
   (`create_partial_replica`, `hosted_plain.rs:82`, `hosted.rs:139`) is a store opening, a
   new epoch, not a change of one. Wave 3's server test `judgement_inputs_take_a_seq`
   (section 9) drives every writer in the table, and a new writer of these inputs adds
   its row there and here.

A JWT principal's grants are not a server input: they are fixed for the life of its
connection (`AuthMiddleware` resolves the `Principal` once per connection), and a changed
grant reaches the server only as a new connection with a fresh token, which
`docs/STRUCTURE_INDEX_FRESHNESS.md` handles as a resubscribe.

So a `seq` names one state of everything an answer reads. An answer reads its entries,
the judgement inputs and the counter (`as_of`, the last `seq` taken) under one read lock,
so two answers with the same `as_of` on one connection saw the same state.

Why a counter and not a stamp from the state vector: yrs state vectors count
inserts only, and an update that only deletes (removing `custom["icon"]` or a tag,
undeleting, which removes `deleted_at`, deleting the text that held a hashtag) leaves the
state vector as it was, so two different entries would carry the same stamp. Why the
epoch: the index is not persisted, so `seq` starts again at every open; the epoch tells a
reopened store's counters apart from the last open's. A `seq` is only ever compared with
another `seq` of the same epoch.

`NodeFields` (`crates/pimble-crdt/src/node_doc.rs:120`) already carries what the study's
list names: `parent_id`, `placed_under`, `node_type`, `title`, timestamps, `deleted_at`,
`became`, `attached_to`, entered `tags`, `text_tags`, `custom` (icon, color, background,
theme, `explicit_title`, the share marker `custom["share"]`, a mount's `MountRef`), `fields`
(`field:*`), and a metanode's viewer and source.

Derived reads are methods on `Entry`, each written to give exactly what the `NodeDoc`
method of the same name gives today, because repair's determinism depends on it:

| `Entry` method | must equal | today at |
|---|---|---|
| `placement()` | `NodeDoc::placement` (None when uninitialized or tombstoned; an unparseable `parent_id` reads as absent) | `node_doc/transactions.rs:81` |
| `is_tombstone()`, `is_live()`, `is_initialized()` | `NodeDoc::is_tombstone`, `is_live`, `stored_fields().is_ok()` | `transactions.rs:61,67` |
| `stored_parent()`, `placed_under()`, `attached_to()` | the `NodeDoc` reads | `transactions.rs:73,90,98` |
| `children()` | `NodeDoc::children` (raw list, `None` dropped) | `node_doc/structure.rs:309` |
| `share_marker()`, `mount_ref()`, `theme()`, `icon()`, `color()` | the `custom` key reads | `pimble-core` `custom_keys` |

The index holds an entry for **every held document**, tombstones and uninitialized
documents included, and for nothing else: `entries.keys() == docs.keys()` at all times.

Not in the entry, on purpose: the content itself, the delete-set digest (only convergence
reports read it, at connect; Step 2 adds it when documents leave memory), a parked update
(`NodeDoc::missing`, read from the document by the merge path).

Measured cost in the study: 464 bytes per note, 0.30 MB for Personal. `first_line`,
`data_kinds` and the state vector are inside that estimate's order (state vectors were
42 KB for all of Personal).

### 2.2 The wire and client form: `pimble_core::NodeEntry`

```rust
/// A node as a listing answers it: everything `Node` carries except the
/// document. The one way a client learns a node's structure.
pub struct NodeEntry {
    pub id: NodeId,
    pub parent_id: Option<NodeId>,
    pub node_type: String,
    pub metadata: NodeMetadata,          // title, timestamps, tags (union), text_tags, custom, fields, metanode
    pub stored_children: Vec<NodeId>,    // the stored list, `Entry::children` deduped, itself dropped, first occurrence kept
    pub became: Option<PimbleUrl>,
    pub attached_to: Option<NodeId>,
    pub deleted_at: Option<DateTime<Utc>>,   // serde default, skipped when None
    pub first_line: String,                  // serde default, skipped when empty
    pub data_kinds: DataKinds,               // serde default, skipped when empty
    pub version: EntryVersion,               // `Entry::version`: when the document part last changed
    pub judged: Option<Judgement>,           // in every answer; `None` on a notification's entry
}

/// What the server judged of a node for the principal that asked, which no
/// document says. Separate from the document part on purpose: it changes
/// without any document changing, and has its own freshness rule (`STRUCTURE_INDEX_FRESHNESS.md`).
pub struct Judgement {
    pub access: StoreAccess,                 // as on `Node` today
    pub attachments: u32,                    // as on `Node` today
    pub as_of: EntryVersion,                 // the store's counter when the answer was read
}
```

An entry has two parts with two clocks. The **document part** is every field but
`judged`; it is a function of the node's own document and the same for every principal,
and `version` says when it last changed. The **judgement** is per principal and per
connection; `as_of` says which state of the store it was read from. Neither clock says
anything about the other part.

- `NodeEntry.stored_children` is a function of the node's own document (its list, deduped),
  not of other documents. That makes an entry exact to update from one document's change
  (section 6). It is **not** what `Node.children` is today: `Node.children` is the live,
  filtered list (`Tree::node`, `rules.rs:340`, takes `Tree::get_children`, `tree.rs:331`).
  The field has a new name on purpose, so the compiler finds every reader of the old one.
- **The filtered view** is `HeldStore::live_children(id)`, answered by
  `Pimble::live_children(store, id)`: the stored list with every id dropped whose held
  entry is not live (no entry, uninitialized, or `deleted_at` set), the rule of
  `Tree::get_children` over entries. It is exact once the store is `complete` (all
  entries held, `allEntries`, 0.30 MB for Personal), which every reader of it asks for
  first; on a store that is not complete, ids it lists without a held entry are asked with
  `getEntries` before answering. Readers that test the list today and move to it in waves
  4 and 5 are listed in section 4.4.
- `NodeFields::into_entry(id)` becomes the one mapping of stored fields to an entry, and
  `NodeFields::into_node` (`node_doc.rs:166`) is built on it. `Node` stays as it is on the
  wire for `getNode`; `Node::entry(&self)` and `Node::from_entry(entry, content)` convert.
- A typed `NodeEntry`, not a `Node` with empty `content`, so that every reader that used a
  listing's `content` is found by the compiler, not by a silent empty document.
- `pimble_core::plan::display_label` gets an entry form that reads `first_line` where it
  reads `text_of(content)` today (`plan/mod.rs:229`), with the same rule
  (`label_from_title_and_content`, `:206`).

The state vector stays server-side: no client reads it from an entry.

## 3. Where the index lives and how it is kept

**In `pimble_crdt::Tree`**, beside the documents (`tree.rs:194`): `Tree { root, docs,
index }`. Every path that changes what a `Tree` holds already goes through `Tree`, so the
index is kept there, under the same `&mut Tree` borrow (on the server, under the store
manager's write lock), and no reader can see a document and its entry disagree.

| what changes a document | file:line today | what keeps the entry |
|---|---|---|
| `Tree::new`, `Tree::from_docs` | `tree.rs:228,238` | build an entry per document |
| `Tree::insert_doc`, `take_doc` | `tree.rs:257,262` | insert or remove the entry; `take_doc` hands back `(NodeDoc, Entry)` through a `take_held` so entries move with their documents |
| `Tree::apply_update` (every merge: `apply_node_update_from` via `LocalStore::apply_node_update`, folder merges `local/folder.rs:276`, flush's re-read `:296`) | `tree.rs:283` | refresh the entry when `effect.changed` |
| `Tree::doc_mut` (callers: `local.rs:1152` `node_doc`, `vault_link/out_of_step.rs:165`, `pimble-api` `held.rs:83`) | `tree.rs:252` | returns a `DocMut<'_>` guard (derefs to `NodeDoc`) that refreshes the entry on drop |
| every structural edit (`add_node`, `add_node_with_doc`, `add_attachment`, `move_node`, `tombstone`, `undelete_node`, `set_title`, `set_tags`, `set_custom`, `remove_custom`, `set_node_type`, `touch_modified`, `remove_transplanted`, `plant`) | `tree/editing.rs:17-316`, `tree/shares.rs:205,280` | refresh every document the returned `TreeEdit` names, before returning |
| `Tree::repair`, `repair_held` | `tree/shape.rs:35`, `rules.rs:242` | as structural edits; `repair_held`'s scope trees take entries with their documents (`take_held`), so a scope pass derives nothing again |
| migration from `store.yrs` | `rules.rs:266,320` | builds documents, then `from_docs` |

`NodeDoc::edit` is `pub(crate)` (`node_doc/transactions.rs:30`), but that is not the only
way to write: `NodeDoc::ydoc()` and `data_root()` (`node_doc/data.rs:93,98`) hand out the
yrs document and the `data` root through `&NodeDoc`, and `pimble-board`
(`doc/board.rs:27,33`), `pimble-sheet` (`doc/sheets.rs:19`) and `pimble-discussion` (`doc.rs:218`)
clone that `Doc` and write through it whenever they like, guard or no guard. So a held
document's yrs handles must not be reachable at all:

- `Tree::doc` returns `&HeldDoc`, and `DocMut` derefs to `HeldDoc`: a `#[repr(transparent)]`
  wrapper over `NodeDoc` with every public `NodeDoc` method except `ydoc` and `data_root`
  (it offers `has_missing_updates()` for the one read of `ydoc` on a held document,
  `pimble-api` `held.rs:143`). A cloned `Doc` can outlive any guard, so no guard could
  cover it; the wrapper makes the clone impossible.
- Plugin data written into a held document goes the way `applyEdit` already sends it
  (the comment on `ydoc` says so): build the board, sheet or discussion over a separate
  `NodeDoc` (loaded from `save()`, or the client's own copy), and merge the update it
  answers through `Tree::apply_update`, which refreshes the entry. On the server no code
  writes plugin data into a held document today; it reads it from loaded copies
  (`notices/detect.rs:43-48`).
- Enforced by the compiler, and pinned by a `compile_fail` doctest on `HeldDoc` that calls
  `tree.doc(id).unwrap().ydoc()` (section 9).

Inside the crate every `self.docs[&id].edit(...)` is in a `Tree` method that returns a
`TreeEdit`, and the refresh runs over `edit.touched`.

**Refreshing an entry** is `Entry::of(&NodeDoc)`: `stored_fields`, `text_tags`, `raw_children`,
`left_children`, `first_line`, `data_kinds`, `state_vector`. Cost per merge: `fields()` was
2.4 µs median and 27 µs p95 in the study; the rest reads small maps. A content-only merge
re-reads only what content changes (`text_tags`, `first_line`, `data_kinds`, the state
vector), per `NodeUpdateEffect` (`content`, `data`, `structure`).

**`apply_node_update_from`** (`pimble-server/src/handler.rs:2903`) is where the server sees
both sides of a merge. It reads the entry before and after (replacing `Tree::shape`,
`rules.rs:67`, and `DocShape` with entries), and puts the new client entry on the
notification when the client-visible part changed (section 6). The search feed beside it
is unchanged.

`derive_changes` (`rules.rs:87`) must judge the same values it does now. `DocShape.fields`
is `stored_fields()`, whose `text_tags` is always empty; an entry's `fields` has them
filled from the text. Compared as they are, an update that changes structure and also
types a hashtag would read as a changed `node` root: `MetadataUpdated` where today a list
change gives only `TreeStructure`, and a same-value structural rewrite gives
`MetadataUpdated` instead of `TreeStructure`. So `derive_changes` compares the `node` root
as stored: `Entry::stored_eq(before, after)` compares `fields` with `text_tags` left out.
A hashtag change is content, and earns `ContentUpdated` from `effect.content` as today.

## 4. Readers

### 4.1 Server readers that move onto the index

| reader | file:line | what it reads today | under Step 1 |
|---|---|---|---|
| `Tree::live_fields` | `crdt tree.rs:318` | `stored_fields` + a walk of the text | the entry's `fields`; no walk |
| `Tree::get_children`, `has_node`, `list_node_ids`, `get_node_info`, `require_node` | `tree.rs:288-341` | `placement`, `children` per document | entries |
| `Tree::subtree_ids`, `collect_subtree` | `tree.rs:343` | fields per document | entries |
| `Tree::documents_under` | `tree.rs:271` | `stored_parent` of every document | entries |
| `Tree::attachments_of`, `attachment_counts` | `tree/editing.rs:101,117` | `attached_to` of every document | entries |
| `Tree::roots_above`, `document_root`, `node_any`, `deleted` (Recently Deleted) | `rules.rs:164,299,360,403` | fields of every document | entries |
| `Tree::shape` / `derive_changes` | `rules.rs:67,87` | `stored_fields` + `children` | entries (section 3) |
| `Tree::analyze`, `validate_tree`, `repair`, `repair_held`'s grouping and its "awaited" check | `tree/shape.rs:17,79`, `rules.rs:242` | `placement`, `attached_to`, `is_tombstone`, `raw_children`, `left_children`, `placed_under`, the share marker | entries; gated, section 5 |
| scope groups and share claims (`Tree::scope_groups`, `Tree::share_claim`, `move_or_transplant`'s judgement) | `rules.rs:187`, `tree/helpers.rs:65`, `tree/shares.rs:52` | fields, lists, share markers | entries |
| `LocalStore::get_children` | `pimble-store/src/local.rs:1549` | `get_node` per child (whole document encoded) | entries, for the new listing RPCs (section 7) |
| `StoreManager::get_children` (mounts) | `pimble-store/src/manager/nodes.rs:141` | the mount node, then the source's children | entries |
| `getChildren`, `getNodes` handlers | `pimble-server/src/handler.rs:5658,5004` | `Tree::node` per row: `save()` of each document | unchanged for old clients (section 7); new methods answer entries |
| `listDeleted` | `handler.rs:5626` | `Tree::deleted` | entries |
| `resolveLink` | `handler.rs:5610` | `became` hops | entries |
| `resolve_mount`, `ensure_store_open` | `handler.rs:2447`, `manager/mounts.rs:17` | the mount node's `MountRef` | entries |
| `Reach` (scoped reads, writes, notification delivery) | `handler.rs:224` | subtree walks of the plain store's tree | entries; the rules do not change |
| notices and watches | `pimble-server/src/notices/watches.rs:52` | subtree walk | entries |
| the vault link's catch-up | `pimble-server/src/vault_link/reconcile.rs:125` | the document's state vector first; `doc_diff` only for a document that is unseen, ahead or dirty (wave 0, built) | the entry's state vector in place of the document's |
| query metanodes (new, D5) | today on the client, `pimble-api/src/metanode.rs:202,335` | every held document | the server, over entries; section 8 |

### 4.2 Readers that still need whole documents (unchanged in Step 1)

| reader | file:line | why |
|---|---|---|
| `getNode` / `Tree::node` (one node, for a view) | `handler.rs:4979`, `rules.rs:340` | the editor joins the whole document |
| `syncNodes`, plain link reconcile | `handler.rs:6107`, `sync_link/reconcile.rs:25` | diffs; the state vectors could come from entries (Step 2) |
| vault link pushes and `compare_at_connect` | `vault_link/outbound.rs:395`, `reports.rs:32` | diffs and delete-set digests |
| flush | `handler.rs:2728-2770`, `local.rs:1509`, `local/folder.rs:296` | writes documents |
| `take_cutting`, `plant`, `fresh_content` (transplant) | `tree/shares.rs:125,205`, `node_doc/content.rs:373` | copies content |
| search backfill and indexing | `handler.rs:3254,3475,3511` | text and units |
| backlinks re-check | `handler.rs:6618` | `links()` of each hit |
| `applyEdit`'s merge, the repair edits themselves | `handler.rs:2903`, `tree/shape.rs:54` | they write documents |
| `listAttachments`, `listDiscussions` | `handler.rs:5234` | a discussion's messages are its content |
| text and links conditions of a query metanode | section 8 | exact match over text (D5) |

### 4.3 Client readers (`pimble-api`) that move onto entries

| reader | file:line | today | under Step 1 |
|---|---|---|---|
| `HeldStore` | `pimble-api/src/held.rs:31` | a `Tree` of documents | entries (section 6.2) |
| `Pimble::hold_store` | `api.rs:329` | two `syncNodes`: every readable document, whole | `allEntries`: every readable entry, tombstones included |
| `Pimble::listing`, `children`, `held_node` | `api.rs:285,277,247` | held documents, missing ones fetched whole | entries; missing ones by `getEntries` |
| `Pimble::tags_in` (every Properties open) | `api.rs:369` | `fields()` of every document: a text walk each | entries' `tags` and `text_tags` |
| `Pimble::walk` | `api.rs:395` | documents | entries |
| `held_doc_fields`, `any_fields` | `api.rs:426,432` | a held document's fields | the entry; `any_fields` asks `getEntries` (tombstones included) |
| names: `find_anywhere`, `short_name` | `names.rs:266,323` | `live_fields` of every held document | entries |
| `TreeView` for `HeldView`: `bare`, `parent`, `children`, `label` | `tree_view.rs:41,60,64,88` | `live_fields` (a text walk), `Tree::node` (`save()`), `text_of` | entries; `label` by the entry form of `display_label` |
| `tree_view.rs:182` (a move's parent check) | `tree_view.rs:182` | held document's `parent_id` | entry |
| `shown`, `shown_after` | `view.rs:157,197` | held documents, reconciled by state vector | entries; `shown_after` asks `getEntries` for the affected ids |
| `held_now` | `view.rs:143` | `fetch_one` (whole document) for a `local_documents` store, else the held document | the held entry; the `local_documents` branch goes with that flag (section 7) |
| `rejudge` | `view.rs:226` | `fetch` of the named nodes, whole, merged into held documents for their judgement | `getEntries`: entries arrive judged and their judgements are taken by `as_of`, never refused for an unchanged document (`STRUCTURE_INDEX_FRESHNESS.md`) |
| themes: the theme in force, theme nodes | `themes.rs:55,63,120` | walk, then every held document | entries name the theme nodes (`node_type == theme`, `custom["theme"]`); a theme node's document is loaded on demand with `Pimble::doc` |
| query metanodes | `metanode.rs:202,335`, `matching.rs:130` | the whole held store | `matchNodes` on the server (section 8) |
| references scan, `rows_pointing_here` | `references.rs:144` | `sheets_of` of every walked node's content | entries find the nodes whose `data_kinds` has tables; only those documents are loaded (`Pimble::doc`) |
| sheets' `Book` | `book.rs:307,334` | walk with content | entries for names and fields; documents of the named sheets only |
| `Pimble::edit`, `doc`, `refresh` | `api.rs:456,264,500` | the held document | the client's document cache (section 6.2) |
| `split.rs`, `recipes.rs` | `split.rs:67-157` | `Pimble::doc` | unchanged: through the document cache |

### 4.4 App readers of a row's content

The app keeps the `Node` of every row it ever loaded, content included
(`pimble-app/src/events/view.rs:82` into `state/nodes.rs:55`), and decodes the whole
document for each row's label (`state/tree_rows.rs:14,20`). Under Step 1 a row holds a
`NodeEntry`; a view that shows a document holds the document through its own session
(`doc_session.rs`) or `Pimble::node`. Readers of `node.content` from a row signal today,
each moved to its view's document in wave 4: `properties/tags.rs:121`,
`discussions/margin.rs:88,173`, `discussions.rs:275,636,1077,1149,1172`,
`sheets.rs:426,756`, `sheets/in_text.rs:889`, `fields.rs:92`, `app/navigation.rs:111`,
`plugins/mount.rs:311`, `events/panes.rs:17`, `import.rs:383`. Writers that store bytes
into a row signal (`editor.rs:385,515`, `boards/collab.rs:125`, `discussions.rs:260,424`,
`sheets.rs:404,553`, `sheets/reads.rs:157`, `fields.rs:67,132`, `sheets/in_text.rs:810`)
keep those bytes in the view's own state instead.

Readers of `Node.children` as the live list, which move to `live_children` (section 2.2)
when `children` becomes `stored_children`: the expand chevron
(`state/tree_rows.rs:370-372`, `!n.children.is_empty()`), the row cache's children
(`state/nodes.rs:36`) and its "had children" check (`events/view.rs:51`), the importer's
walk (`import.rs:350`), the MCP outline and its counts (`pimble-mcp`
`tools/read_tools.rs:557-562`) and `get_node`'s "children: N" (`tools.rs:315`), and the
CLI's `Children:` line (`pimble-cli/src/main.rs:1582`). Each answers exactly what it
answers today: a folder whose children are all deleted shows no chevron and counts 0.

The lists are from a grep at `cf41328`;
wave 4 makes it complete by removing `content` from the row type, so the compiler names
every reader left.

## 5. Repair on the index, and how it is proven

`Tree::analyze` (`tree/shape.rs:79`) reads only structure. Moving it onto entries changes
no rule; the risk is an `Entry` read that differs from the `NodeDoc` read it replaces in a
corner (an unparseable id, an uninitialized document, a repeated list entry, a `LEFT_`
key). Repair has ping-ponged before when its inputs were not exactly a function of each
document (memory `project_repair_convergence_placed_under`), so wave 2 is gated:

1. **A differential oracle.** Wave 2 keeps today's document-reading analysis as a test-only
   function, `analyze_from_documents`, and asserts `analyze() == analyze_from_documents()`
   (issues, parent rewrites, list rewrites, in order) after every step of the randomized
   convergence test and in every repair unit test. It can fail: any `Entry` read that
   disagrees with its `NodeDoc` read changes an issue or a rewrite on some seed.
2. **The index check.** `Tree::check_index()` (test builds and `debug_assertions`) asserts
   `entries.keys() == docs.keys()` and `entry == Entry::of(doc)` for every document
   (every field but `version`, which the index stamps). The
   convergence test calls it after every operation, merge, repair and transplant; it fails
   the moment any path changes a document without refreshing its entry.
3. **The seed sweep**, on the release build, before and after wave 2, both must pass all
   600 seeds (the bar set on 2026-09-22):

   ```bash
   flock /tmp/claude-1000/pimble-heavy.lock scripts/guarded.sh timeout 2h \
     env PIMBLE_CONVERGENCE_SEEDS=$(seq -s, 1 600) \
     cargo test --release -p pimble-crdt three_replicas_converge
   ```

   plus seeds 76 and 1 named alone (the two historical ping-pong patterns):
   `PIMBLE_CONVERGENCE_SEEDS=1,76`. The debug build runs seed 2 as today.
4. **Partial replicas.** `cargo test --release -p pimble-store` (`repair_held`, the
   partial-replica tests around `local.rs:2435-2484`) and the sharing suites
   `cargo test --release -p pimble-server --test share --test share_upkeep`.

Wave 2 merges only with all four green on its head. The PR says which seeds ran and how
long the sweep took.

## 6. Keeping entries correct

### 6.1 On the server

- **Concurrent merges.** A merge and its entry refresh happen in the same `&mut Tree`
  call, under the store manager's write lock (`handler.rs:2913`). Readers take the read
  lock. There is no window where a document and its entry differ.
- **Repair.** Repair's own edits go through `Tree` methods that refresh what they touch,
  and repair reads entries that are exact (section 5). The 250 ms debounce is unchanged.
- **Moves and transplants.** `move_node` refreshes the three documents its `TreeEdit`
  names; `take_cutting` only reads; `plant` inserts new documents (new entries);
  `remove_transplanted` refreshes the tombstoned subtree.
- **Partial replicas and scope sets.** A member's replica holds only its scopes'
  documents; the index holds entries for exactly those. `repair_held` moves documents into
  per-scope trees and back with their entries. Vault scope sets (`scopes.json`) are not
  read from the index: the hosted server holds no decoded documents for a vault store and
  has no index (unchanged; `pimble-store/src/vault.rs:1-50`).
- **Mounts.** A mount node's `MountRef` is in its entry's `custom`. A mount's children are
  entries of the source store, addressed by the canonical `(StoreId, NodeId)`.
- **Store open.** `LocalStore::open_on` (`local.rs:841`) builds the index in `from_docs`
  after `load_node_docs` (`:980`) and before repair. D2: nothing is read from or written
  to disk for it.
- **The browser worker** runs the same server over OPFS (`pimble-worker/src/worker.rs:99`),
  so it builds and keeps the same index with no code of its own. The page reaches the new
  RPCs over the `MessagePort` like every other (`web/src/worker_mode/backend.rs`).
- **The relay face and replicas** are ordinary servers holding `Tree`s: same index.
- **The counter and what it covers** (section 2.1). A change of how a replica is held,
  by any writer in section 2.1's table, takes a `seq` under the write lock and is broadcast on the store's subscription as
  `StoreChangeKind::AccessChanged`, carrying that `seq` as `at` (section 7); so is
  `SharesEnded`, which already exists. Every notification that took a `seq` carries it
  as `at`: a change with an entry has `at == entry.version`, `AttachmentChanged` has the
  `seq` of the attachment's change. An answer's `as_of` and its judgements are read under
  one read lock with the entries (section 2.1).
- **A closed store ends its subscriptions.** `closeStore` drops their sinks
  (`handler.rs:4945`, `Subscriptions::remove_store`, `:1151`); wave 3 makes sure each
  subscriber then sees its stream end (over RPC and over the worker's port alike), so no
  subscription spans two opens of a store, and so none sees two epochs.
  `closing_a_store_ends_its_subscriptions` (section 9) pins it.

### 6.2 On the client

`HeldStore` (`held.rs:31`) becomes:

```rust
pub(crate) struct HeldStore {
    pub entries: HashMap<NodeId, NodeEntry>,   // tombstones kept, `deleted_at` set
    pub docs: DocCache,                        // documents read whole, bounded
    pub judged: HashMap<NodeId, Judged>,       // the judgement, its `as_of`, the session it came in, its floor
    pub session: Option<u64>,                  // the current subscription's session (freshness rule 1)
    pub epoch: Option<u64>,                    // the current session's epoch
    pub floor: u64,                            // the store-wide floor of this session (freshness rule 6)
    pub absent, complete, live, store_access, generation,  // as today
}
```

- **Entries stay current from the store's subscription.** `StoreChangedNotification`
  (`pimble-rpc/src/types.rs:1098`) gains `entry: Option<NodeEntry>`: the node's entry
  after the change, with `judged: None`, sent whenever the change altered its document
  part. The server computes it once per change in `apply_node_update_from` and
  `broadcast_tree_edit` (`handler.rs:2883`). A content-only change that moved neither
  `text_tags`, `first_line` nor `data_kinds` carries none; the yrs bytes still ride along
  for the documents the client holds whole (`DocCache`) and for views (`doc_session.rs`),
  exactly as today. A client takes an entry for a node it holds, and for any node once the
  store is `complete` (a new node is heard of this way, as today).
- **The document cache** holds documents that a caller read whole (`Pimble::doc`, `edit`,
  `refresh`, a theme node, a sheet for references): at most 64 documents per held store
  (the cache is `HeldStore::docs`, as above; built so in wave 5 U3), least recently used
  first out, kept current by the subscription's bytes while held,
  and reconciled on resubscribe (below), exactly as held documents are today. 64 is a
  starting value measured in wave 5 (section 9), not a decision for Joe: it bounds MCP
  agents that edit many notes in a row and is far below a store. A document is never kept
  because a listing named it. An update heard for a document while it is being fetched
  into the cache (the server may have read it before that change) is kept for the fetch
  and merged into the fetched copy before it is cached (`held::fetching`, wave 5 U4); a
  fetch that spanned a lost subscription answers its copy without caching it, since
  nothing heard what changed in the gap.

- **Freshness** has its own document, `docs/STRUCTURE_INDEX_FRESHNESS.md`, part of this
  contract: the seven rules, resubscribing, `Rejudge`, and each case walked through. In
  short: only the current subscription session's messages are taken; a session has one
  epoch; the document part is replaced by a higher `seq` (or by any entry of the session's
  epoch when the held one is older than it); the judgement comes only from answers and is
  replaced by an `as_of` at least the held one's (or by any answer of a newer session);
  and a judgement is current only when its `as_of` reaches the floor that heard changes
  (`AccessChanged`, `AttachmentChanged`, `NodeMoved`) have raised.

## 7. RPC and API changes

All additive except where marked. Listed again in `docs/API_CONTRACT.md` section 3c.

| change | what |
|---|---|
| new `listEntries { store_id, node_id }` → `{ store_id, entries }` | a node's children as entries, in stored order, live ones only, through a mount to its source like `getChildren` (`handler.rs:5658`); judged like `getChildren` |
| new `getEntries { store_id, node_ids, include_deleted }` → `{ entries }` | the named entries the principal may read; tombstones only with `include_deleted` |
| new `allEntries { store_id }` → `{ entries }` | every entry the principal may read (filtered by `Reach`), tombstones included with `deleted_at` set: what `hold_store` asks, which holds tombstones today (it syncs every readable document) and keeps them (section 6.2), so a refresh drops none (freshness rule 7) |
| new `matchNodes { stores, source, skip, today }` → `{ hits, scanned }` | a query metanode's match, evaluated on the server (section 8) |
| answers of `listEntries`, `getEntries`, `allEntries`, `matchNodes` | carry `epoch` and `as_of` at the top, and each entry its `judged` (`STRUCTURE_INDEX_FRESHNESS.md`) |
| `StoreChangedNotification.entry: Option<NodeEntry>` and `at: Option<EntryVersion>` | serde default; older clients ignore them. `at` is the `seq` the change took, on every notification that took one (6.1) |
| new `StoreChangeKind::AccessChanged` | how the store is held on this server changed (a role, read-only or comment roots, scope roots); carries `at`. An older client skips a notification it cannot parse (`pimble-api/src/rpc.rs:219-233`), so it skips this one and keeps today's behavior |
| `getChildren`, `getNodes` | **unchanged in shape and behavior** (whole documents), kept for older clients; no current client calls them after wave 5; `Tree::node` per row then runs only for those |
| `pimble_api::Backend` | gains `entries`, `child_entries`, `all_entries`, `match_nodes`; `children` and `fetch` (whole documents per row) are removed from the trait in wave 5 |
| `Pimble::children`, `listing`, `walk` | answer `NodeEntry` (`Walked.node` becomes `Walked.entry`) |
| `Pimble::node`, `doc` | unchanged: one node, whole |
| plugin ABI | `ApiCall::Children`/`Fetch` replaced by `Entries`, `ChildEntries`, `AllEntries` and `MatchNodes`, and changes carry `entry` and `at`; `ABI_VERSION` 7 → 8; the library plugins (`plugins/`) rebuilt and re-signed in the same release; a plugin built for 7 is refused at load with the existing sentence (docs/PLUGINS_CONTRACT.md, "ABI 8") |
| `StoreCapabilities::local_documents` | no real backend sets it (`backend.rs:115,129`; the plugin ABI's capabilities never carry it, `pimble-plugin-abi/src/api.rs:278,306,316`); only the router's test double `ENCRYPTED` (`router.rs:561`) sets it, to test the router. Wave 5 removes the flag, the `passes_through` branches (`api/subscriptions.rs:132`, `view.rs:144,198,237`, `metanode.rs:308`), the ABI's mentions of it, and that field of the test double, whose routing tests stay |

**Old clients.** A client uses a server of its own version or newer
(`pimble-server/src/local.rs:107-140`), so an older `pimble-mcp` or `pimble` CLI can be
joined to the app's newer server. It calls `getChildren`/`getNodes` and expects whole
documents: those answer as before, so it keeps working. A newer client never talks to an
older server (it asks it to hand over), so it may rely on the new methods. Desktop, web and
hosted server ship together, as for every wave of `docs/API_CONTRACT.md`. When the old
listing methods may be removed is Open for Joe (section 12).

## 8. Query metanodes on the server (D5)

- The matcher (`pimble-api/src/matching.rs`) moves into `pimble-crdt` (`crdt/src/matching.rs`),
  pure and wasm-safe, so the server and the tests use one copy. `Matcher::matches` takes an
  `Entry` and a way to reach the document: `matches(entry, || doc)`.
- The server walks each named store from its tops (`names::store_tops`, moved with it)
  over entries, skipping internal kinds and not descending mounts, exactly as
  `metanode.rs:335-358` does today, and judges each node:
  - tag, no-tag, type and field conditions read the entry (entered tags and `text_tags`);
  - text and links-to conditions read the resident document (`doc.text()`,
    `doc.links()`), only for nodes that passed every cheaper condition (the matcher already
    orders conditions by cost). No search index, no stemming, no 2 s lag: what matches is
    exactly what matches today (D5). In Step 2 "the resident document" becomes a cache load.
- `today` comes from the client (the date the person sees), so a date field compares as it
  does today whatever the server's clock or time zone.
- Sort, dedup and limit run on the server (`metanode.rs:360-362`); hits come back as
  entries with the stores scanned, so the client's forest and its warnings are unchanged.
- Reach: each store is matched over what the principal may read; a store it may not read
  is skipped, as `hold_store` failing skips it today.

**Built in wave 3** (`crates/pimble-crdt/src/matching/`, `pimble-server/src/handler/match_nodes.rs`,
`pimble-rpc/src/types/match_nodes.rs`):

- The matcher is `pimble_crdt::matching`; `matches(entry, || doc)` loads the document at most
  once, and `matches_fields` is the same judgement over a node's fields as an entry holds them
  (text tags filled), for the client paths that read a whole document anyway. The walk, sort,
  dedup and limit are `find_in_tree` and `rank`, which the server and the client's held stores
  both call. Reading a typed number or date moved to `pimble_core::typed` (the sheet's cells
  and the matcher read typing the same way; `pimble-sheet` depends on `pimble-crdt`, so the
  matcher could not reach it there).
- `names::store_tops` stays in `pimble-api`: it is a one-line `Addr` wrapper over
  `Store::shown_roots`, which is already shared through `pimble-core`. The server's tops are
  the place's node, else the roots of the shares a scoped principal holds (what its own
  replica would show), else `shown_roots`; a node the principal may not read is neither
  judged nor entered.
- The wire: `matchNodes { stores: [{ store_id, under? }], source, skip: [[store, node]],
  today }` → `{ hits: [{ store_id, entry, key }], scanned: [{ store_id, epoch, as_of }] }`.
  `stores` is the source's `within` as the client resolved it; a hit's `key` is what the
  server sorted it by, so the router merges hits from several backends in exactly the order
  one server would have given them. A store not readable, not open or encrypted is not
  scanned. A source that is not a match, or names a condition the server does not know,
  looks nowhere.

## 9. Tests (each can fail)

| piece | test | fails when |
|---|---|---|
| wave 0 | `vault_catch_up_diffs_only_what_is_owed` (server, `tests/` with the stub accounts service): reconnect a synced vault link over 50 documents, one edited | `doc_diff` is called for an unchanged document (a counter on it), or the edited one is not pushed |
| index derivation | `entry_matches_document_reads` (crdt): for each corner (uninitialized, tombstone, unparseable `parent_id`, repeated and unparseable list entries, `LEFT_` keys, attachment, share marker, mount) every `Entry` method equals its `NodeDoc` read | any derived read differs |
| index upkeep | `every_tree_edit_keeps_the_index` (crdt): each `Tree` method in section 3's table, then `check_index()` | any path changes a document without refreshing its entry |
| `doc_mut` guard | `doc_mut_refreshes_on_drop`: rename through `doc_mut`, read `live_fields` | the entry is stale |
| no yrs handle on a held document | a `compile_fail` doctest on `HeldDoc`: `tree.doc(id).unwrap().ydoc()` and `.data_root()` | either compiles, so plugin data could be written past the index |
| entry versions | `entry_versions_advance` (crdt): a rename, a tag removed (delete-only update) and a typed hashtag each raise `seq`; a plain keystroke keeps it; `judgement_changed` takes a `seq` and leaves every entry's `version`; a rebuilt index has a new epoch | a client-visible change keeps its version, a keystroke bumps it, or a judgement input does not advance the counter |
| hashtags (D4) | `text_tags_come_from_the_index`: merge an update typing `#idea`, then `live_fields(id).text_tags`; and assert no `node` root key was written | the tag is missing, or anything was stored |
| first line | `first_line_follows_text`: an untitled note's label through a merge, cut at 25 characters with the ellipsis | the label differs from `display_label` over the document |
| repair | section 5: the oracle, `check_index` in the convergence test, 600 seeds, partial-replica and sharing suites | any analysis differs or a seed does not converge |
| notifications | `derive_changes_from_entries_names_each_kind` (crdt): the existing `derive_changes` cases over entries | a kind differs |
| notifications with hashtags | `derive_changes_ignores_text_tags` (crdt): one update that adds a child to the list and types `#idea`, and one that rewrites a structural value to the same value and types `#idea`; kinds equal today's (`TreeStructure` and `ContentUpdated`, no `MetadataUpdated`) | the filled `text_tags` make the `node` root look changed |
| listings | `list_entries_ship_no_documents` (server): `listEntries` on a folder holding a 1 MB note answers under 4 KB and equals `getChildren` minus content | content leaks or a field is missing |
| old clients | `get_children_still_answers_whole_documents` (server) | an older client would get empty documents |
| scoped reads | `entries_respect_reach` (server `tests/share.rs`): a scoped member's `allEntries`, `getEntries`, `listEntries`, `matchNodes` name only its scopes | an entry outside a share is answered |
| mounts | `list_entries_through_a_mount` | the source store's entries are not answered, or answered under the mounting store's id |
| notification entries | `notification_carries_the_new_entry`: a rename and a typed hashtag carry entries; a plain keystroke carries none | the client would miss or over-send |
| client held state | conformance suite (`pimble-api/src/conformance.rs`): `tags_in`, `walk`, `find_anywhere`, `short_name`, `shown`, themes, `rows_pointing_here` answer exactly as before on the same fixture | any answer differs |
| stale answers | `older_entry_never_replaces_newer` (`pimble-api`, a fake backend that holds a `getEntries` answer read before a rename and delivers it after the rename's notification) | the held title goes back to the old one |
| judgement, unchanged document | `rejudge_takes_access_with_an_equal_seq` (`pimble-api`, fake backend): an entry held as `Edit`, `as_of` 40; `AccessChanged { at: 41 }`; `rejudge` answers the same `version` with `Read`, `as_of` 41; `Pimble::node(..).access` is `Read` and current, and the pane's lock effect (`editor::set_read_only`, app test over the same fake) fires | an equal document `seq` drops the answer's judgement (the review's blocker), or the pane stays writable |
| judgement, late answer | `late_answer_never_undoes_a_rejudge` (`pimble-api`): after the case above, deliver a `getEntries` answer read at `as_of` 40 with `Edit`; then, in a fresh fixture, deliver it before the `rejudge` answer | access goes back to `Edit`, or the `as_of` 40 judgement reads as current after `AccessChanged { at: 41 }` |
| judgement floors | `heard_changes_raise_floors` (`pimble-api`): `AttachmentChanged` makes its host's judgement not current until an answer at its `at`; `NodeMoved` stamps the derived subtree `as_of = at`; a node `inherit` cannot derive is asked | a stale count or access reads as current |
| shares ended raise the floor | `shares_ended_raises_the_store_floor` (`pimble-api`, fake backend): entries under two scope roots held `Edit`, `as_of` 40; `SharesEnded { at: 41 }` for one root; then a `getEntries` answer read at `as_of` 40 with `Edit` | a judgement at `as_of` 40, under either root, reads as current after `SharesEnded { at: 41 }`, or the late answer is taken as current |
| the gap before the ack | `answers_before_the_ack_are_not_taken` (`pimble-api`, fake backend that holds the subscription's ack): a `getEntries` sent after asking to subscribe and before the ack, answered after the ack | the answer is taken, or the store reads as live before the ack |
| tombstones in `allEntries` | `all_entries_keeps_tombstones` (server and `pimble-api`): a `complete` store holding a deleted node resubscribes; `allEntries` answers it with `deleted_at` set | the tombstone is left out of the answer, or the refresh removes it and marks it `absent` |
| grant change while disconnected | `resubscribe_judges_everything_again` (`pimble-api`): end the subscription, change the fake server's access with its counter not moving (a new token) and, in a second run, moving; resubscribe | any held judgement keeps the old access, or reads as current before the refresh answers |
| reconnect, same server | `reconnect_takes_its_own_refresh` (`pimble-api`): end the subscription, rename on the server, resubscribe to the same epoch | the refresh's entry is dropped and the old title stays (the review's wording blocker) |
| answers from an old session | `answers_from_before_a_resubscribe_are_not_taken` (`pimble-api`): a `getEntries` sent before the subscription ends is answered after it is remade; an event from the ended stream is delivered after the new one starts | either is taken, or the call hands its caller the untaken answer |
| server restart | `restart_replaces_every_entry` (`pimble-api`): a new epoch whose `seq` (3) is below the held one (50) carries a rename; a held id the new server does not answer | the rename is refused for its lower `seq`, or the unanswered id stays held |
| refresh and new nodes | `refresh_keeps_nodes_heard_after_it_was_read` (`pimble-api`): on a `complete` store, an `allEntries` refresh read at `as_of` 60, and a node made at `seq` 61 heard before the answer arrives | the new node is removed for being missing from the answer |
| epoch inside a session | `another_epoch_in_a_session_resubscribes` (`pimble-api`): a notification of another epoch on a live stream | it is compared with held entries instead of making the store `lost` |
| mounts | `mount_entries_are_held_under_the_source` (`pimble-api`, conformance server with a mount): `listEntries` through the mount, then `AccessChanged` on the source | the entries are held under the mounting store, or the source's change leaves them current |
| counter on the server | `judgement_inputs_take_a_seq` (server), one case per writer in section 2.1's table (`grant::refresh` down to `Read`, its grant change, a share granted since, `record_ended_roots`, `link_hosted_store`, `create_replica_from`, `setStoreSync` linking and unlinking, the plain and the vault hosted store linked and their roots added again, `cloudRelayStore` and stopping it): each that changes an input sends `AccessChanged` (`SharesEnded` for ended roots) with a new `seq`, and a `getEntries` after it answers `as_of` at or above it with the new judgement; `last_sync` and `via_relay` writes take none. The `setStoreSync` case is the review's: a replica held `Read` re-linked as `Full`, then a `getEntries` read before the write delivered after a `Rejudge` read after it | a writer's change keeps the counter where it was, an answer stamps the old judgement with the new `as_of`, or the stale answer replaces the `Rejudge`'s |
| store close | `closing_a_store_ends_its_subscriptions` (server, over RPC and through the worker backend) | a subscriber's stream outlives the close, so it could see a second epoch |
| cached documents on resubscribe | `resubscribe_reconciles_cached_documents` (`pimble-api`, conformance server): `Pimble::doc` a note, end the subscription, edit the note on the server, resubscribe; the cached document has the edit, a further edit merges with nothing missing, and `edit` writes over the current text | only entries are refreshed and the cached document stays behind |
| client holds no documents | `hold_store_holds_entries_only`: after `tags_in` and `walk` on a 200-node store, `DocCache` is empty | a document was fetched whole for a structure read |
| doc cache bound | `doc_cache_keeps_at_most_64` | more are held |
| metanodes (D5) | `match_on_server_equals_match_on_documents`: every condition kind (tags, text tags, type, fields with dates, text, links-to, sort, limit) over a fixture, against today's client matcher kept as a test oracle | any hit or order differs |
| app rows | `rows_hold_no_content` (app, `tree_row_tests.rs`): a loaded folder's row signals carry entries, labels from `first_line` | a row decodes or keeps a document |
| browser | `cargo check --workspace --target wasm32-unknown-unknown` and `web`'s tests (CI job "cargo check (web, wasm)") | the worker or page path breaks |

## 10. Measurements that show the targets were met

Wave 5 adds `crates/pimble-server/examples/index_memory.rs` (a counting global allocator,
as the study's harness used, run on a copy of a store passed by path; never Joe's real
stores, and the test app on its own port, `PIMBLE_APP_ADDR=127.0.0.1:7473`). It prints, for
each store, before (the base commit) and after (the wave's head):

| measure | before (study) | target |
|---|---|---|
| server: index bytes | none | under 0.5 MB for Personal (464 B per note measured) |
| server: open time | Personal 169–208 ms (`open_in`) | within 10% of before |
| server: per-merge entry refresh | none | p95 under 50 µs over a replayed edit stream |
| client `pimble_api` heap after `tags_in`, `walk` and one query metanode | about the documents' heap: 174.8 MB Personal, 112.5 MB Family | under 2 MB per store |
| `listEntries` on the folder holding `edabbfd5` | 6.5 MB of base64 (`getChildren`) | under 64 KB |
| vault link reconnect, synced, Personal | `doc_diff` of 654 documents (14.9 MB encoded) | 0 diffs encoded |
| app RSS, release build, store copies, after Properties, the theme picker and a query metanode | the 288 MB second copy present | that copy gone: RSS down by at least 250 MB against before on the same steps |
| `pimble-mcp` (or the shared MCP host) after a whole-store tool | 265 MB anon seen | under 20 MB above its idle |

Numbers go in the wave 5 PR and in `docs/EFFICIENCY_STUDY.md` as "Step 1, measured". No
rounding up, and a target missed is reported as missed with its cause.

## 11. Build order: waves, one PR each

Each wave is one reviewed PR into `develop` (CLAUDE.md "CI"). Per `rust-test-cadence`,
each runs `cargo check --workspace --tests`, the tests of the crates it changes and their
dependents, and wave 2 the gate in section 5.

0. **Vault link: state vectors before diffs.** `vault_link/reconcile.rs:125` compares the document's
   state vector with `progress.known` and skips `doc_diff` when it is neither unseen, ahead
   nor dirty. Independent of everything else; server only. Test: wave 0's row.
1. **The index in `pimble-crdt`.** `Entry`, `StructureIndex`, `DataKinds`, `NodeEntry` in
   `pimble-core`, `NodeFields::into_entry`; `Tree` keeps the index (section 3) with the
   `DocMut` guard, `HeldDoc` and `take_held`; `check_index`; entry versions; every server reader in 4.1 except repair
   and the RPC rows reads entries; `Tree::live_fields` stops walking text; `DocShape` and
   `Tree::shape` replaced by entries in `derive_changes`. No wire change.
2. **Repair on the index.** `analyze`, `validate_tree`, `repair`, `repair_held`, scope
   groups and share claims read entries. Gated on section 5; the oracle stays as a test.
3. **The server's wire.** `listEntries`, `getEntries`, `allEntries`, `matchNodes` (the
   matcher moved into `pimble-crdt`), the notification's `entry` and `at`,
   `AccessChanged`, answers' `epoch`, `as_of` and judgements, every judgement-input writer
   in section 2.1's table under the write lock and through `judgement_changed` (the four
   `StoreManager` writers take `&mut self`), a closed store ending its subscriptions, the
   `Backend` methods and their RPC and worker implementations, the server tests in section 9. `getChildren` and
   `getNodes` unchanged.
4. **App rows hold entries.** Row state is `NodeEntry`; labels from `first_line`; every
   reader in 4.4 reads its view's document. The app still calls today's `Pimble` methods
   and keeps only the entry of what they answer, so this wave stands alone and removes the
   per-row content cache (up to 21 MB) and the per-row decode for labels.
   *Built (branch `structure-index/wave4-rows`):* `AppStore::node_data` holds
   `Signal<NodeEntry>` (`state::row_entry` fills `first_line` and `data_kinds` from what
   today's methods answer, and drops the content). A pane asks for its node (`GetNode`)
   and the answer opens its view; the discussion lists keep their own copies
   (`discussions::copies`), the notes formulas read are held by `sheets::reads`, embedded
   sheet nodes come from the answer to their ask, a field write is the backend's
   (`BackendCommand::SetField`), and the Properties panel's text-tag counts are the
   editing pane's. Rows' `stored_children` carry the list the API answered until wave 5
   brings `live_children`.
5. **`pimble_api` holds entries.** `HeldStore` as in 6.2 with `DocCache` and the freshness
   rules (`STRUCTURE_INDEX_FRESHNESS.md`) with their tests; every reader in
   4.3 moves; `Pimble::children`/`listing`/`walk` answer entries; query metanodes call
   `matchNodes`; `local_documents` and `passes_through` removed; the MCP, the CLI and the
   plugin host follow; ABI 8 and the library plugins rebuilt. The measurements in
   section 10. Assumes the shared MCP host (docs/MCP_CONTRACT.md, "One MCP for every
   agent") has landed, as Part 3 of the study orders.
   *Built in wave 5 (branch `structure-index/wave5`), with what differs from or adds to
   the text above:*
   - Judgement inputs: `create_replica_from`, the vault link's `link_hosted_store` (a
     store linked, and roots added again) and `cloudRelayStore` with its stop take a `seq`
     too.
   - Attachments are counted per node from a reverse index the structure index keeps
     (`Tree::attachment_count`), not over the whole store per answer; `getNode` and
     `getChildren` use it as well.
   - Caps: `getEntries` names at most `MAX_GET_ENTRIES` nodes and `matchNodes` at most
     `MAX_MATCH_STORES` places; more is refused with a sentence, and `Forest::find` splits
     its places into requests of that size and merges the hits.
   - `Router::entries` and `child_entries` answer an away store's placeholder root as
     `children` did.
   - `Forest::find` asks the server (`matchNodes`); the client's scan stays only as the
     test oracle.
   - `pimble_api::entries` (`EntryState`) and `pimble_api::doc_cache` (`DocCache`) are the
     pure held state, I/O-free and tested on their own. Choices made there, beyond
     `STRUCTURE_INDEX_FRESHNESS.md`: the document cache is per held store (64 each, not 64
     per `Pimble`); sessions and `asked_at` come from one process-wide counter
     (`next_ask`), and a session begins at the subscription's ack; floors belong to a
     session and are cleared when a new one begins; `SharesEnded` raises the store's floor
     as `AccessChanged` does; a moved or new subtree inherits its parent's access, stamped
     at the change, only from a parent whose judgement is current and only for nodes whose
     judgement was current before the change (or a new node, which holds no
     attachments), the rest keeping their floor and being asked; a `NodeMoved` without an
     `at` drops the subtree's judgements, to be asked again.
   - A resubscribe refreshes the entries (`allEntries` for a complete store, else the
     held ids with tombstones) and reconciles the cached documents by sync.
     `AccessChanged` reaches callers as `Change::AccessChanged`.
   - A change heard while a document is being fetched into the cache is kept and merged
     into the fetched copy before it is cached (`held::fetching`); a fetch that spanned a
     lost subscription is answered but not cached.
   - `pimble_api::Backend` loses `children` and `fetch`; `entries`, `child_entries`,
     `all_entries` and `match_nodes` are required. `StoreCapabilities::local_documents`
     and the `passes_through` branches are gone.
   - Plugin ABI 8: `ApiCall::Entries`, `ChildEntries`, `AllEntries` and `MatchNodes`
     (answered by `ApiReply::Entries` and `ApiReply::Matched`) replace `Fetch` and
     `Children`, each judged by the plugin's approval; `ChangeWire` carries `entry` and
     `at`. A plugin built for ABI 7 is refused with the usual sentence. Viewers count a
     card's subtasks with `ForestEntry::child_count`; `pimble_crdt::entry_of_node` and the
     SDK's `entry_label` are shared.
   - Files split by responsibility on the way: `pimble-mcp`'s `sheet_tools/`, the
     timeline viewer's `timeline/` and `layout/`.
   - Measured (section 10, `docs/EFFICIENCY_STUDY.md` "Step 1, measured"): `listEntries`,
     the client's heap and the MCP's whole-store walk meet their targets. Open time and
     the refresh of a content merge miss theirs, because an entry's `text_tags` and
     `first_line` each read the note's whole text. Index bytes miss too (0.88 MB for
     Personal against 0.5 MB), not yet broken down by part.
6. **Docs.** CLAUDE.md (the `pimble-crdt` row, "Search index" neighbor paragraph, the
   collaboration-shape notes that name the row cache) and `docs/NODE_DOCUMENT_CONTRACT.md`
   section 2 say the index exists and is derived; `docs/EFFICIENCY_STUDY.md` gets the
   measured results. Can ride wave 5 if it stays reviewable.

## 12. Open for Joe

1. **When the old listing methods go.** `getChildren` and `getNodes` keep answering whole
   documents so that an older `pimble-mcp` or CLI joined to a newer app server keeps
   working (a client uses any server of its version or newer). Removing them needs a
   client version floor the server enforces, which does not exist today. Recommended: keep
   them, unused by current clients, until Step 2 lands, then add the floor and remove them
   in that release. The alternative is to remove them in wave 5 and accept that an older
   `pimble-mcp` sees empty folders until it is updated.

Nothing else in this contract is a new decision: D1–D7 cover direction, rebuild at open,
no content in listings, hashtags as index data, server-side metanodes with exact text
matching, the memory budget (Step 2) and no compaction. The choices made here (the index in
`Tree`, a typed `NodeEntry`, entries on notifications, `first_line` and `data_kinds` in the
entry, a 64-document client cache, the plugin ABI bump) change no behavior a person sees;
any of them can be overruled in review.
