# Documents at rest: Step 2 of the efficiency plan

Status: drafted 2026-12-10 from `docs/EFFICIENCY_STUDY.md` ("Step 2: documents at rest on
the server"), whose plan Joe approved on 2026-12-07 (D1 to D7). Step 1, the structure index
(`docs/STRUCTURE_INDEX_CONTRACT.md`, waves 0 to 5), is on `develop` at `3ffa02e`; line
numbers here are at that commit.

What Step 2 is for: an open store stops being its decoded documents. Today
`LocalStore::open_on` decodes every `nodes/*.yrs` and keeps every one for as long as the
store is open (`pimble-store/src/local/open.rs:284`, `local.rs` field `tree`). On Joe's
three stores that is about 307 MB of the desktop app's 448 MB at idle (the 2026-12-09
memory round). After Step 2 the server holds, per open store, the structure index (under
1 MB for Personal) and a bounded working set of decoded documents.

## In brief: documents at rest as built (Step 2 of docs/EFFICIENCY_STUDY.md, 2026-12-10) (moved from `CLAUDE.md` 2026-12-17)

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


## 1. The rules this keeps

- **Nothing about storage changes.** A node's document is still `nodes/{id}.yrs`, written
  by the same atomic write, with the same merge-before-write rule
  (`docs/STORE_FOLDERS_CONTRACT.md` rules 2 to 4). No file is added to the store folder;
  outside it, each computer keeps a private copy of every document it writes, in its own
  state directory (section 5, "The private copy"; Joe, 2026-12-10). The index is still
  derived from the folder and rebuilt at every open (D2). A store written by this version opens in the last
  one and the other way round.
- **One way to write.** Every write still merges into a decoded document through `Tree`
  (`applyEdit`, structural edits, repair, folder merges). A document at rest is never
  written: a write first brings it back (section 4). Nothing writes a file except
  `write_node`, from a decoded document.
- **Everything is co-editable.** Nothing here is a projection or a mirror. A document at
  rest is simply not in memory; its file is it (with this computer's private copy merged in
  when read, section 5).
- **The index stays exact.** An entry is a function of its document. Holding the entry
  without the document must not change what any reader sees: every reader in section 6
  answers exactly what it answers today, at rest or not.

## 2. Two words

- **Held**: the store has the document. Exactly the documents with an index entry: every
  `nodes/*.yrs` that loaded at open, plus every document created or merged since. What
  "held" meant in Step 1, unchanged.
- **Resident**: held, and decoded in memory now. A held document that is not resident is
  **at rest**: it is its file in the folder, merged with this computer's private copy of
  it when there is one, and that is exactly what the entry was derived from or more
  (section 5 says how that is checked).

`Tree` keeps the index for every held document and decoded documents for the resident
ones; `LocalStore` decides which are resident and moves documents between the two.

## 3. `Tree` with documents at rest (`pimble-crdt`)

`Tree { root, docs, index }` keeps its shape. What changes is the invariant:
`index.keys()` is the held set, `docs.keys()` is a subset of it (was: equal).

- `Tree::doc(id)` is removed. In its place `Tree::resident(id) -> Option<&HeldDoc>`, so
  that every caller that read `tree.doc(id)` is named by the compiler. The new name has the
  old shape, so a blind rename compiles: each call site is decided by hand against section
  6. **"Is held" means "has an entry"** (`Tree::is_held`), never "`resident` is `Some`":
  `handler/edits.rs:361` decides from it whether an edit makes a new document, which drives
  authorization. `doc_mut` becomes `resident_mut`.
- `Tree::is_resident(id)`, `Tree::resident_ids()`.
- `Tree::rest(id) -> Option<NodeDoc>`: stop holding `id` decoded, keep its entry. Only
  `LocalStore` calls it, and only for a document that is clean (section 4).
- `Tree::wake(id, doc: NodeDoc) -> Result<Woke>`: hold `doc` decoded for an entry held at
  rest. `Woke::AsIndexed` when `Entry::of(doc)` derives the same as the held entry (every
  field but `version`); otherwise the file changed under the store (section 5) and the
  caller treats it as a folder merge: `wake` refreshes the entry and answers
  `Woke::Changed { before: Entry }`. Waking a resident or unheld id is an error.
- `Tree::from_entries(root, entries)`: a tree with every entry and no document resident
  (the streaming open, section 7). `Tree::from_docs` stays (tests, migration, `Tree::new`).
- **Every method that reads or writes a document names the documents it needs, from the
  index, before it changes anything**, and fails with `CrdtError::AtRest(Vec<NodeId>)`
  when any of them is at rest. The set per method:

  | method | documents it needs |
  | --- | --- |
  | `add_node`, `add_node_with_doc`, `add_attachment` | the parent (or host); the new id if held |
  | `move_node` | the node, its stored parent, the new parent |
  | `move_or_transplant`, `transplant` | a plain move's three; for a transplant, everything its three steps touch, asked for before the first: the live subtree and its attachments, the stored parent, the new parent |
  | `tombstone` (`remove_node`, `remove_transplanted`), `undelete_node` | the subtree it walks and the parent list it edits |
  | `set_title`, `set_tags`, `set_all_tags`, `set_custom`, `remove_custom`, `set_node_type`, `touch_modified` | the node |
  | `repair` | the documents its analysis rewrites (`parent_rewrites`, `list_rewrites`); the analysis itself reads only entries |
  | `repair_held` | the union over every scope it will repair, asked before any scope is repaired (a refusal after one scope's repair would drop that scope's edit) |
  | `take_cutting` | the subtree and its attachments |
  | `plant` | the new parent |
  | `apply_update(id, ..)` | `id` when held (an unheld id is created only when the merge works and leaves something, integrated or parked: bytes that do not merge, or an update that holds nothing, make no document) |

  The precondition is checked first, so an `AtRest` error leaves the tree exactly as it
  was, and the caller may wake what it names and call again (section 4).
- `take_held` / `hold_taken` (scope repair) move an entry with its document when the
  document is resident and alone when it is not.
- `check_index` checks every resident document against its entry, and the held set
  against the index. `check_analysis` (the differential oracle of the Step 1 contract,
  section 5) needs every document: it runs only when every held document is resident,
  which the crate's own tests and the convergence test arrange.
- Two derived values join `Entry`, because readers over the whole store need them and
  would otherwise wake every document (section 6): `deletes: [u8; 32]`
  (`NodeDoc::delete_set_digest`) and `parked: Option<Vec<u8>>` (`NodeDoc::missing`). Both
  are refreshed where the state vector is, and only when the merge changed something;
  `check_index` covers them. Neither reaches `NodeEntry` (the wire is unchanged).
  `parked` is read again after **every** merge, even one that integrated nothing: an update
  that only parks reports `changed = false` and changes `missing()` and nothing else. A
  write through `resident_mut` (`set_aside_parked`) derives the whole entry again on drop.
- A merge's effect says, beside `changed` (what a client sees and what is announced),
  `stored`: whether what `NodeDoc::save` encodes changed. That is `changed`, or a change to
  what waits unintegrated: a parked update, or deletes that arrived before what they delete
  (yrs's pending delete set, which `missing()` does not see).
  `NodeDoc::waiting_digest` digests both and is `None` when nothing waits. No entry keeps it:
  no reader over the whole store needs it (a document's waiting deletes show in its state
  vector as the structs it lacks). The store marks dirty on `stored`, never on `changed`
  (section 4).

## 4. The document cache (`pimble-store`)

`LocalStore` keeps, beside the tree:

- `dirty: HashSet<NodeId>` (today's): **pinned**. A dirty document is never put to rest;
  `flush` writes it and it becomes evictable. A merge marks its document dirty when its
  effect is `stored` (section 3) or the merge made the document; "held more than the
  file" (a private copy's merge, the folder watch's) compares what waits unintegrated too
  (`waiting_digest`). A merge that only parks deletes is otherwise clean, and would rest
  with its deletes in no file (found in review, 2026-12-10).
- `open: HashSet<NodeId>`: **pinned**. The documents someone has open, set by the server
  from presence (`docs/PRESENCE_CONTRACT.md`: a session's `open` document, from a client
  of this server or from a link). Subscriptions are per store
  (`docs/API_CONTRACT.md` wave 5), so presence is the server's only knowledge of what is
  open. The set is recomputed from presence's own state whenever it changes, so a pin goes
  when its session expires (the 30 s TTL) or its link closes, as the session does. A
  document open but not resident stays at rest until something needs it. Pins change only
  latency: a write wakes what it needs whatever is pinned.
- `used: HashMap<NodeId, u64>`: a tick per resident document, raised when it is woken and
  when a write touches it (every `TreeEdit.touched`, every merge).
- `weight: HashMap<NodeId, u64>`: per held document, the length of its file as last read
  or written. What the cache counts, since yrs does not report its heap. Resident heap is
  about 12 to 19 times this (study section 1); the budget is in these bytes.
- `budget: u64` (section 9 sets it).

**Waking** (`LocalStore::wake(&mut self, ids)`, async): read each at-rest document's file
and its private copy (16 at a time, as the open did), decode the file, merge the copy into
it (section 5, "The private copy"), check the file against `disk_hashes` (section 5), and
`Tree::wake` the merged document. A file that is gone or does not load is an error naming the document:
the store does not invent an empty document for a node it holds. A file that does not
load may be half written by a tool that writes in place (Pimble writes by rename): the
wake reads it again after 50 ms, three times, before it errs.

**Writing through the cache** (`LocalStore::resident(|tree| ...)`, async): call the
`Tree` method; on `AtRest(ids)`, wake `ids` and call it again. Each retry wakes at least
one more document, so it ends; a bound of 8 rounds stops a bug from looping. Every
`LocalStore` and `StoreManager` method that writes goes this way, and so becomes `async`.
Nothing outside `pimble-store` gets a `&mut Tree` (`tree_mut` goes): a caller that took
any error from a `Tree` edit as "the node is gone" would take `AtRest` so too
(`handler/flush.rs:108`). A write that spans two stores (a transplant: `take_cutting`
here, `plant` there, `remove_transplanted` here) wakes what all three need, on both sides,
before the first of them.

**Reading without waking** (`LocalStore::peek(&self, id) -> Peeked<'_>`, async): the
resident document when there is one, otherwise the file decoded, with the private copy
merged in, into a document the caller drops when done. A peek writes nothing: when the copy
held what the file lacks, the file gets it back at the document's next wake. A peek never enters the cache, so a reader that passes over many
documents (a reconcile, a search backfill, a convergence report) costs one document at a
time and evicts nothing anyone is using. A peek under the manager's read lock is
consistent with the entry as far as this process goes: nothing here writes a held document
without the write lock. Another process can change a file at rest; a peek then answers the
file as it is (newer than the entry, or older: section 5), and the folder watch reconciles
the two shortly. Every peek reader takes content as of some moment (a diff to send, text to
index, a picture to copy), so a newer file is as good as a newer merge, and an older one is
the section 5 case. A peek of a resident document raises its tick.

**Trimming** belongs to the manager, which holds the budget for all its stores (section 9):
`StoreManager::trim` collects every store's evictable documents (resident, neither dirty
nor open) with their ticks (one counter for the whole manager) and weights, and puts the
least recently used to rest until the evictable weight is within the budget
(`LocalStore::rest`). Called after every flush, after every write the manager makes, and
after open. A `LocalStore` used without a manager (tests, the CLI's offline paths) trims
itself against a budget of its own the same way. The manager's write lock is held
throughout, so a reader can never see a document vanish under it.

**Locks.** All of this runs under the store manager's `tokio::sync::RwLock`, which may be
held across `.await`. A wake reads files while holding the write lock: about 28 µs per
document at p50 and 43.7 ms at worst (the study's on-demand latency). Readers that may wait
on a write are the ones that wait today.

## 5. Files that change under the store

A document at rest has no copy in memory, so the store must know its file is the one the
entry came from. `disk_hashes` (today's: a hash of the bytes this process last read or
wrote per document) is kept for every held document, at rest or not.

- **Wake or peek of a file whose hash is the recorded one**: the file is the document.
  `Woke::AsIndexed` is then certain unless the private copy added something (a file read
  at open can lack what the copy holds, written over while the store was closed), and a
  debug build asserts it.
- **A different hash**: another computer or process wrote the file since
  (`docs/STORE_FOLDERS_CONTRACT.md` rule 3). A wake takes it as the folder watch would:
  `Woke::Changed`, the update announced is `doc.diff_since(before.state_vector)`, the
  effect is derived from the two entries, and it is queued as a `FolderMerge` like any
  other, which the folder watch's tick drains and announces, as it does today. A write that
  wakes a document takes its "before" (for `derive_changes` and notices) after the wake,
  so the edit's announcement says only what the edit changed and the folder's change is
  announced once, by the folder merge. A peek answers the file as it is; the folder watch
  merges it shortly (`absorb_node_file`, which for a document at rest is exactly this
  wake).
- **A file that may hold less than the entry says**: its state vector does not cover the
  entry's, or the two vectors are equal and the delete digests differ (a digest can only
  say "differs", and a delete does not advance a state vector, so an equal vector with
  other deletes is taken as possibly less). A tool wrote an older copy over a document at
  rest (a backup restore, a sync tool resolving a conflict without a conflict copy; every
  Pimble process merges before it writes, rule 2). A resident document survives this and
  is written back; a document at rest survives it through its private copy (below): the
  wake merges the copy in, and the merged document is the document. Only when **the file
  and the private copy both** lack what the entry said does the store log an error naming
  the document, take what the two hold (the entry follows it), and report the document
  as **regressed** (`take_regressed`). The server then asks every link of the store to
  reconcile again at once, as a reconnect does, so peers send back what this side lost;
  peers learned this side's newer vector at their last connect and would otherwise push
  nothing until the next one. That leaves one way to lose an edit, as before Step 2: the
  file is written over and this computer has no copy of what it wrote (its data
  directory was cleared, or the copy could not be written), and no peer has it.
- **A file that is gone or does not load** while its document rests (deleted, truncated,
  unreadable; the wake's three tries have failed) makes that document **unreadable**, and
  only that document (review, 2026-12-10). Before Step 2 it was in memory and nothing
  noticed; now it must not take the store down with it:
  - Readers over many documents skip it with a warning naming it (`DocumentUnreadable`)
    and go on with the rest: a listing (`get_children`), a plain link's reconcile (its
    pull, its pushes, its whole-document sends), `syncNodes`'s answer (the caller then
    pushes its own copy), the vault link's catch-up (the document stays marked, and is
    sent once its file loads) and its snapshots (none is taken; the log keeps
    everything). A read of that document alone (`getNode`) answers the error.
  - A write to it is refused, for that document alone. It is not made again from the
    incoming update: an update merged into nothing parks behind what the file held, and
    the store does not stand a lesser document in for one it holds (section 4, "Waking").
    A plain link skips the update with a warning and the remote sends it again at a later
    reconcile; a peer whose push is refused takes it as a refusal of that document
    (`is_refusal`), leaves it for a later connect, and keeps its link up.
  - The document comes back when its file does (a sync tool finishing, a restore): the
    folder watch wakes it as any changed file, and the next reconcile fills it in.

### The private copy (Joe, 2026-12-10)

Each computer keeps its own copy of every document it writes, outside the folder, where
no sync tool reaches: `<state dir>/docs/{id}.yrs`, the store's per-computer state
directory (`<data dir>/pimble/stores/<store id>/`, beside `sync-state.json`,
`docs/STORE_FOLDERS_CONTRACT.md` rule 1; in the browser the same path on its OPFS disk).
A store opened without a state directory (a bare `LocalStore`: the importer, a test)
keeps none.

- **Written with every write of a node file.** `write_node` writes `nodes/{id}.yrs`, then
  the same bytes to the copy, atomically (a temporary and a rename, as the file). A copy
  that cannot be written is logged and left as it was; the write of the file stands.
- **Merged when a document is read from its file.** A wake (every path that wakes: a
  write's, the folder watch's `absorb_node_file`, a conflict copy's merge) reads the file
  and the copy and merges the copy into the file's document; the merged state is what
  the document is. A copy whose bytes are the file's is not decoded. When the copy held
  what the file lacks, the document is marked dirty, so the next flush writes the file
  back with it, and it is not reported regressed. A peek merges the same way for the
  reader and writes nothing. A document that was resident already holds everything its
  copy does (the copy is written from it), so a merge into a resident document reads no
  copy.
- **Missing is not an error.** A fresh computer or a cleared data directory has no copy:
  the folder's file alone is the document, as before copies existed, and the copy is
  written at the document's next write. A copy that does not read or load is logged and
  taken as missing.
- **Never the store's truth.** Open reads the folder alone: entries, the index and
  everything derived come from `nodes/`, and the copies are not listed or read. A copy is
  only ever merged into a document the store holds, at the moment it is read from its
  file. A copy of a document the store does not hold (one whose file is gone from the
  folder, or any stray file) is ignored; nothing reads it as a document. It is left in
  place rather than cleaned, since it may be the last trace of something a person wrote,
  and costs only its bytes.
- **Removed with the store.** The copies live in the state directory, so removing a store
  or a replica, which removes its state directory (`removeReplica`), removes them. No path
  removes a held document's file today (a delete is a tombstone); one that comes to purge
  a document removes its copy in the same step.
- **What it costs.** Disk: the bytes of every document this computer has written since,
  once more, in the data directory, at most the size of the folder's `nodes/` (about
  20.7 MB for Joe's three stores). Time: one more file write per document written, one
  more file read per wake and per peek of a document at rest (a missing copy is a failed
  open). Memory: nothing.

### When a file cannot be written

Another program can hold a node's file so that replacing it is refused, for a moment or for
good (a sync tool or a virus scanner, on Windows). The disk layer waits a little
(`pimble_host`'s `disk/held.rs`); after that the edit stands in memory, dirty and pinned,
and the server writes it again every 30 seconds while the store is open.

- **A change to the tree that stands is announced and answered as done**, whatever its
  flush said: create (a node, an attachment, a mount), move, transplant, delete, put back,
  and a metadata write. An error would say nothing was done, and the caller would do it
  twice or not show it.
- **The answer's `unsaved`** is the sentence that says no file holds the change yet, and
  why; it is absent when one does. A create looks at the new node's file alone, any other
  change at every document it touched. A caller that shows things to a person says it (the
  app's status bar, the command line, an import's count), and the MCP says it to the agent
  after the tool's answer. A plugin is not told, since its ABI has no word for it: the app
  that runs the viewer says it in the status bar, and a plugin's tool has it after its
  answer. Any other may leave it, since the node is there and takes edits.
- **`saveStore`** writes everything now and answers the nodes no file holds yet.
- **Closing does not drop what could not be written.** `closeStore` writes the store first.
  When that fails it answers **-32013 `unsaved_changes`** (`{stores: [{store_id, name,
  nodes, reason}]}`, the reason in plain words) before anything is stopped, and the store
  stays open with its links running. `force: true` closes it whatever its folder says, even
  when the folder is gone. The changes are then lost: the private copy (above) is written
  only after the store's own file, so a change the folder refused is in neither. What a
  link already sent is still on the other side.
- **The app asks.** One dialog names the stores and why, with "Try Again" and "Close
  Anyway"; putting it away leaves them open (`pimble-app/src/unsaved.rs`). Quitting, by any
  way a window closes the app, and "Restart to update" save first and ask the same way
  ("Quit Anyway", "Update Anyway"), and after 600 ms without an answer say what they wait
  for (`leaving.rs`). Anything the window sent after the question is asked about again
  before it goes, and the process waits up to 10 seconds for its server to stop, which
  writes once more when no call is under way (`PimbleServer::stop`). Closing a window into the tray closes nothing. Quitting a window
  whose server is another process's asks nothing: that server keeps the changes and keeps
  trying.
- **Where nobody can be asked.** A server told to stop by a signal (`pimble-cli server`,
  `pimble-mcp`) writes what it can and says in its log which stores it could not save;
  `pimble-cli server` also ends with an error. A `handOver` to a newer Pimble is refused
  with -32013 while something is unsaved, since the newer one would open the files without
  it; the newer one then says whose changes hold it up instead of waiting for the port. A
  server in the app's own process that no longer answers is stopped and started again,
  with only the log to say what it could not write. A computer that shuts down ends the process without asking. In the
  browser the app offers no "Close Store", and a tab closes without asking.
- **`removeReplica`** closes with `force`: its folder is deleted next, and it was already
  refused if the remote lacks something.
- **`manifest.json` is read before it is replaced**, to take in what another computer wrote
  there. When it is there and cannot be read it is not replaced; a later flush does both.

## 6. Readers

Each reader of a decoded document on the server, and what it does under Step 2. "Entry"
means it reads the index and needs no document; "peek" reads without waking; "wake" makes
the documents resident because it writes them. Paths are in `crates/`.

| reader | where | under Step 2 |
| --- | --- | --- |
| `getNode`, `getNodes`, `LocalStore::get_node`, `get_node_any` | `pimble-store/src/local/documents.rs:102,110` | peek |
| `syncNodes` (diffs), `node_diff_since` | `documents.rs:71`, server `handler/edits.rs:331` | peek every named document and answer `diff_since` as today: a delete does not advance a state vector, so an equal vector is no proof the peer lacks nothing; the server's vectors come from entries |
| `node_state_vector` | `documents.rs:64` | entry |
| `applyEdit` / `apply_node_update_from` and `derive_changes` | `handler/edits.rs` | wake (a write), before "before" is taken; `derive_changes` already compares entries |
| whether an edit makes a new document (authorization) | `handler/edits.rs:361` | entry (`is_held`) |
| `edits.rs:216-249` (what a parked update waits for) | `handler/edits.rs` | entry `parked`, then the resident document after the merge |
| `edits.rs:399-401` (notice detection's "before") | `handler/edits.rs` | peek before the merge |
| structural edits, repair (`repair_store_tree`, open's repair) | `handler/tree_edits.rs`, `handler/repair.rs`, `local/edits.rs` | wake, through `resident` |
| transplant (`take_cutting`, `plant`), moves' blob copying | `handler/moves.rs:37-166,238,355` | wake the subtree (a write follows); the list scan at `:37` reads entries |
| flush | `local/documents.rs:125`, `folder.rs:296` | unchanged: only dirty documents are written, and they are resident |
| folder watch, `absorb_node_file`, conflict copies | `folder.rs:430-480`, `pimble-server/src/folder_watch.rs:217` | wake (section 5) |
| plain sync link reconcile | `pimble-server/src/sync_link/reconcile.rs:83,137` | entries' vectors to ask with; peek every document to diff against the remote's vectors (as `syncNodes`: an equal vector proves nothing of deletes); wake what the remote sends (a write) |
| vault link pushes | `vault_link/outbound.rs:119,433` | peek |
| vault link catch-up | `vault_link/reconcile.rs` | entry vectors and delete digests (as today's reads of the documents); peek what it sends |
| convergence reports, `compare_at_connect`, out-of-step judging | `vault_link/reports.rs:9`, `out_of_step.rs:43-165`, `connection.rs:391` | entry (`state_vector`, `deletes`, `parked`); `set_aside_parked` wakes its one document |
| share upkeep, share markers, wraps, sweep | `share/mod.rs:159-187`, `share/upkeep.rs:70,343`, `share/wraps.rs:125`, `share/sweep.rs:46`, `share/rpc.rs:41,140` | entry (markers are in `custom`); a document read for its content is peeked |
| `Reach`, notices and watches, notices' ancestor chain | `handler/reach.rs:32,50`, `notices/watches.rs:129,262`, `notices/run.rs:144` | entry |
| notifications that carry a document | `handler/notifications.rs:77` | peek |
| search: backfill, debounced indexing, `nodes_to_index`, backlinks re-check | `handler/index.rs:155-210`, `handler/search.rs:166-178`, `handler/indexer.rs` | `nodes_to_index` over entries; each batch peeks (load, index, drop) |
| pictures named by documents, people | `pictures.rs:80,276`, `people.rs:218` | peek for the documents' content; entries where fields suffice |
| `listAttachments`, `listDiscussions`, who can open | `handler/nodes.rs:65-267`, `handler/who_can_open.rs:33,43` | entries; peek for a discussion's messages |
| the browser worker (same server over OPFS) | `pimble-worker/src/worker.rs` | the same code; its search rebuild at every open is the backfill above, so it streams too |

The list is from a grep at `3ffa02e`; removing `Tree::doc` makes the compiler name every
reader left, as removing `Node.content` did for the app in Step 1.

## 7. Opening a store

`open_on` reads `nodes/` as it does today (16 files at a time), and for each file decodes
the document, derives its entry, records its hash and weight, and drops it. It never reads
the private copies (section 5): a copy holding more than its file reaches the document at
its first wake, and is announced then as a folder merge. The tree is
built with `Tree::from_entries`. Peak memory during open is the 16 documents in flight,
not the store.

- **Migration** of a store from before node documents (`store.yrs`) still decodes every
  document at once: it builds them from the old document. It runs once per store, and the
  migrated documents are written and put to rest before open returns.
- **Repair at open** runs over entries and wakes only the documents it rewrites; open then
  flushes and trims.
- **A file that does not load** is skipped with a warning, as today.
- Open time stays about what it is (the documents are still decoded once each); the
  measurements say how much it moved.

## 8. A busy link

A sync link merging many documents nobody has open (a first reconcile, a peer catching up)
wakes each one it writes, and each stays dirty until the next flush (750 ms debounce), so
the resident set during a burst can exceed the budget by what one flush interval brings.
That is bounded by the burst, not the store, and the trim after the flush brings it back.
Reads during the same burst (diffs to send, reports) peek and add nothing. Step 2 measures
a full reconcile of Personal into an empty replica (section 10) and reports the peak; if
it is large, the link flushes after every batch it applies instead of waiting for the
debounce.

## 9. The budget (D6)

The budget is set from the measurements in section 10: large enough that the documents a
person moves between (a handful of notes, an agent's working set) stay decoded, small
enough that idle memory does not grow with the store. Proposed: **2 MiB of file bytes**
across all of a server's stores, beside what is pinned. Joe's three stores' `nodes/` are
about 20.7 MB in all (`EFFICIENCY_STUDY.md` section 1), so 2 MiB is about a tenth of
everything: a few hundred typical notes (the median is 1 to 2 KB on disk), at most about
38 MB of heap at the worst ratio measured. The measurements may move it.
It is a constant, not a setting a person sees; tests set it (`StoreManager::with_doc_budget`,
and `PIMBLE_TEST_DOC_BUDGET` under the `test-budget` feature, section 10). Whether it should
become a setting is for Joe (section 12).

The budget is per server, not per store: the manager holds it and trims the stores
together, least recently used first across all of them.

## 10. Tests and measurements

Tests (each can fail):
- `pimble-crdt`: every method in the section 3 table refuses with `AtRest` and leaves the
  tree unchanged when a document it needs is at rest, and does its work after a wake.
  `wake` answers `AsIndexed` for a file it wrote and `Changed` for a file changed under it.
- `pimble-store`: open holds no document resident; a write wakes what it needs and leaves
  the rest at rest; a dirty or open document is never trimmed; trim respects the budget
  in LRU order; a peek does not change residency; an at-rest document whose file another
  process wrote is announced as a folder merge on wake; reopen after edits at rest. The
  private copy: every write writes it; a missing copy is the file alone until the next
  write; an older file put over a document at rest (store open or closed) is merged back
  from the copy, dirty, written back and not regressed; removing the state directory
  removes the copies; open reads the folder alone and never a stray copy; and
  `two_computers_through_a_sync_tool_converge` at budget zero and unlimited.
- **Every server test with nothing kept**: in tests the budget is
  `PIMBLE_TEST_DOC_BUDGET` (zero when unset; read only under the `test-budget` feature,
  enabled for `pimble-server`'s and `pimble-store`'s tests as `index-check` is), so by
  default the budget is zero, so every document nobody has open and nobody has left dirty goes to rest after
  every write and every flush. The whole existing server suite (sharing, relay, vault, sync
  links, search, notices, folders) then runs against documents at rest.
- The repair oracle (`check_analysis`, which compares repair over entries with repair over
  documents) needs every document resident, so it is off while any is at rest. The crate's
  own tests and the convergence test keep everything resident; the server's sharing suites
  also run once with no limit (`PIMBLE_TEST_DOC_BUDGET=unlimited`), so the oracle still
  covers repair on real sharing paths.
- The convergence test and its seed sweeps, unchanged (`three_replicas_converge`, 600
  seeds and `1,76` on the release build) if repair or `Tree`'s edits change, which they do
  (the `AtRest` preconditions).

Measurements, on a test instance (its own port through `PIMBLE_APP_ADDR`, scratch XDG
directories, copies of Joe's three stores), footprint `RssAnon + VmSwap`:
- idle before and after (target: the index plus what is open; today 448 MB, of which 307 MB
  is decoded documents);
- opening and editing ten notes, then idle;
- an MCP agent reading 400 notes;
- a full reconcile of Personal into an empty replica: peak and after;
- store open time before and after;
- latency of the first edit of a note at rest.

## 11. Build order

One PR, in units that each compile and pass:
1. `pimble-crdt`: residency in `Tree`, `AtRest`, `wake`/`rest`/`from_entries`, the two new
   entry fields, tests.
2. `pimble-store`: the cache (wake, peek, trim, weights, open pins), the streaming open,
   async write paths, the test budget, tests.
3. `pimble-server` and every other caller: each reader in section 6; presence sets the
   open pins; trims after flush.
4. Measurements, the study's "Step 2, measured" section, CLAUDE.md.

## 12. Open for Joe

- Whether the budget should be a setting (recommended: no; a constant, set from the
  measurements).
- Decided (Joe, 2026-12-10, option a, "Private copy per computer"): a document at rest
  overwritten by an older copy (something that writes the folder without merging) lost
  what only this computer held unless a peer had it, which the sync-tool convergence test
  showed at budget zero. Each computer now keeps a private copy of every document it
  writes and merges it in when the document is read from its file (section 5, "The
  private copy"). The alternatives were never letting a plain folder store's documents
  rest, and accepting the loss.
