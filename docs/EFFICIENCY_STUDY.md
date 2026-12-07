# Efficiency study (2026-12-07)

Joe, 2026-12-07: "I'm willing to take a step back and examine the whole problem. We have a
real efficiency problem today, and it's only getting worse as users use pimble for more
things."

This study measures where Pimble's memory and time go, explains the causes, and proposes
directions. It changes no code. **Part 1** is measurements. **Part 2** is the design: root
causes, three directions and a recommendation. **Part 3** lists the decisions that are
Joe's.

## Summary

- **Memory is the problem; time is not, yet.** A store loaded into memory takes 12–19 times
  its size on disk: Personal is 14.9 MB on disk and 174.8 MB in memory, Family Management
  5.8 MB and 112.5 MB. The desktop can hold every document twice: once in the embedded
  server, and once more in the app's API cache as soon as Properties, the theme picker, a
  query metanode or a short-name lookup runs. That is about 575 MB of yrs for Joe's three
  stores, about half of the 1.2 GB live footprint.
- **History is not the cause.** With garbage collection on, a document's stored size is
  within 2% of a fresh document holding the same content (median). Rewriting every
  document fresh would save 0.5% of memory on Family Management and 7.2% on Personal
  (3.6% without its one outlier). What costs memory is yrs's in-memory block structure:
  about 470 bytes per yrs struct, one struct per 5–8 characters of text and about 5 per
  paragraph, history or not.
- **What every reader actually needs is tiny.** A resident structure index (parent,
  children order, title, type, tags including hashtags, fields, appearance keys,
  tombstone, share marker, state vector) costs 464 bytes per note: 0.30 MB for Personal,
  0.2% of its documents' 174.8 MB. Loading one document on demand takes 28 µs at the
  median and 1.6 ms at p99. The slowest of the 1,292 Personal and Family Management documents takes 44 ms.
- **Recommendation:** documents at rest, loaded on demand, with a derived structure index
  always in memory. Reach it in two steps. Step 1: make every reader that only needs
  structure use the index, and stop the app's second copy. Step 2: let the server evict
  documents. No general history compaction; fix the two things that inflate documents
  (a new yrs client for every model edit, and canvas data in text documents).

## How this was measured

- **Copies only.** Joe's stores were copied to `/mnt/data2/pimble-eff/stores/`, and every
  run opened a fresh scratch copy of those.
- **Harness.** `/mnt/data2/pimble-eff/harness`, a standalone crate outside the repo. It
  uses path dependencies on this tree at 41f68f5 (release 0.35.0) and a counting global
  allocator, so heap figures are bytes requested from the allocator, not RSS (RSS adds
  allocator overhead and fragmentation). It runs the real code paths:
  - `NodeDoc::load`, the same per-file step as `LocalStore::load_node_docs`;
  - `LocalStore::open_in`;
  - `Tree::take_cutting` then `Tree::plant`, Pimble's own transplant projection, used as
    the "fresh document".
- **Data.** Per-document CSVs are in `/mnt/data2/pimble-eff/results/`. Method details and
  every table are in the session notes
  (`side-session-notes/local_198b8f9e-…/efficiency-measurements.md`, `efficiency-codemap.md`).
- **UI numbers.** These come from the rinch-side memory session's runs, which measured
  the synthetic 1,000-note stores, not from this study.
- **Machine.** Timings were taken on a shared machine and vary by up to 2x between runs.
  Each run is reported.

The stores:

| store | documents | `nodes/` on disk | search index on disk | blobs on disk |
|---|---|---|---|---|
| Personal | 654 | 14.9 MB | 34 MB | 30 MB |
| Family Management | 638 | 5.8 MB | 14 MB | 5.2 MB |
| Apex | 38 | 45 KB | 0.8 MB | – |

Node kinds present: 1,215 notes, 89 folders, 12 metanodes, 7 sheets, 2 canvases, 2 mounts,
1 theme and 1 attached discussion. There are no standalone discussions.

# Part 1: facts

## 1. Memory per note

### Fixed cost

| measure | heap |
|---|---|
| empty bare yrs `Doc` | 536 B |
| empty note (`NodeDoc::new` + `init`) | 6.1 KB |
| empty note, as `Tree::add_node` holds it (including the map entry and its place in the parent's list), n = 1,000 or 10,000 | 6.3 KB |
| empty note on disk | 312 B |

The parent's `children` list grows by 38 bytes on disk per child: a folder of 10,000
children is a 380 KB document.

### What `NodeDoc::init` installs

Nothing. `NodeDoc` is a yrs `Doc` plus five resolved root handles
(`crates/pimble-crdt/src/node_doc.rs:221`). `init` only writes the `node` root, and the
loader never calls it. The handles cost 376–1,508 bytes per document (median 828 B).
There are no observers or subscriptions. The "observer, 16 MiB" in earlier heap profiles
is a single document, Personal `85f88efe`: 1.48 MB on disk, 15.3 MB in memory, a 1.69 MB
`data` root and 104 yrs clients. That memory is yrs's own block store for that document.

### Per content

Fit: heap = a + b × disk bytes, per kind, across the three stores.

| kind | documents | heap / disk (sum) | b (heap per disk byte) | heap per text character |
|---|---|---|---|---|
| note | 1,215 | 13.9 | 9.3 | 46 |
| folder | 89 | 12.7 | 9.9 | – |
| metanode | 12 | 13.1 | 10.9 | – |
| sheet | 7 | 9.4 | 8.8 | – |
| canvas | 2 | 14.1 | 18.0 | – |

Per store, the heap/disk ratio is 11.8 for Personal and 19.4 for Family Management. Family's
notes have many short blocks, and each block costs about 2.4 KB of structure before any
text. Peak heap while loading is only 1.03–1.06 times what stays live, so there is no decode
spike: the cost is the resident document.

**What drives the heap.** Heap tracks the number of yrs structs almost exactly (correlation
0.997, about 470 B per struct). It does not track characters or history. A deleted run is a
single struct however long it was. Even a fresh document keeps one struct per 5–8
characters, because every mark boundary, block and attribute splits a run.

**The two largest documents** are both in Personal:
- `edabbfd5`: 4.9 MB on disk, 43.6 MB in memory (25% of Personal's heap). It has only 1,425
  characters of text but a 5.9 MB `data` root (by CLAUDE.md, that is canvases inside the
  text, `data["board:<id>"]`; the keys were not inspected), 152 clients, and 303k of its
  370k units deleted.
- `85f88efe`: described above.

### `fields()` and `Tree::node`

| call | median | p95 | allocates in proportion to |
|---|---|---|---|
| `NodeDoc::fields()` | 2.4 µs | 27 µs | text length (corr. 0.92): it walks the content for hashtags |
| `Tree::node()` | 7.3 µs | 80 µs | the whole document (corr. 1.00): it calls `save()`, about 1.9 bytes allocated and 2.5 ns per disk byte |

`Tree::node` is what every listing answers with (server `get_children`, `getNodes`, the
client's `listing`). Each row therefore re-encodes its whole document, ships it base64 in
JSON (`Node.content`, `pimble-core/src/node.rs:92`), and the app's per-row node cache keeps
it (`pimble-app/src/state/nodes.rs:55`). Opening the folder that holds `edabbfd5` ships
6.5 MB of base64 to draw one row. `TreeView::parent`, `bare` and `label`
(`tree_view.rs:41,60,88`) walk text or encode the document just to get a parent or a label.

### New yrs clients inflate documents

Every Markdown-level edit (`replace_text` and the other edits in `markdown_edits.rs`, and
`split.rs`; the MCP's and CLI's path) runs `model_edit_steps`
on a freshly loaded copy, so it opens a new `CollabSession` and a new yrs client. A
synthetic note of 9,999 characters:

| how it was written | structs | heap | disk |
|---|---|---|---|
| one client, 9,999 keystrokes | 126 | 69.1 KB | 12.3 KB |
| 200 load→edit→save cycles, each a new client | 324 | 127.5 KB (+85%) | 16.3 KB (+32%) |

In the synthetic "history" stores (50 edits per note), state vectors grew from about 20 to
about 462 bytes per document. Open time went up 2.6x and diff time 2x.

## 2. History bloat

Stored size against the fresh projection of the same current state (Pimble's transplant
path; every document except the three store roots):

| store | stored → fresh (disk) | ratio p50 / p90 / p99 / max | heap stored → fresh |
|---|---|---|---|
| Personal | 14.88 → 13.76 MB (−7.5%) | 1.02 / 1.20 / 1.77 / 3.68 | 174.7 → 162.2 MB (−7.2%) |
| Family Management | 5.79 → 5.74 MB (−0.8%) | 1.02 / 1.16 / 1.27 / 1.55 | 112.3 → 111.8 MB (−0.5%) |
| Apex | 44.1 → 39.8 KB (−9.7%) | 1.09 / 1.20 / 1.58 / 1.58 | – |

- Per document, fresh heap ÷ stored heap is 0.98–0.99 at p50 and 1.00 at p90. 55 Personal
  documents get *bigger* when fresh.
- Of Personal's 12.5 MB heap saving, 7.8 MB is `edabbfd5` alone.
- The worst ratio is canvas `55543d95`: 81 KB stored, 22 KB fresh (3.68x). That is paint
  history; Flatten Layer replaces a layer's operations but leaves yrs tombstones
  (`docs/DRAWING_CONTRACT.md`). The canvas that broke sync (4.9 MB,
  `docs/SYNC_LIMITS_CONTRACT.md`) is very likely `edabbfd5`, the 4.9 MB note with a 5.9 MB
`data` root.

**Conclusion.** With GC on, history costs little disk and almost no memory on Joe's
stores. Compaction is a remedy for pathological documents (canvases, many-client edits),
not for the general problem.

## 3. Residency

**Server side.** `LocalStore::open_on` (`pimble-store/src/local.rs:841`) reads every
`nodes/*.yrs` file, decodes it with `NodeDoc::load`, and keeps every document for as long as
the store is open (`load_node_docs`, `:980`). Heap after open equals the documents' heap to
within 0.05%: an open store *is* its decoded documents. The same holds in the browser,
whose worker runs the same server over OPFS (`pimble-worker/src/worker.rs:99`). On the
hosted server, vault stores hold no decoded documents, only encrypted logs, snapshots and
an offset index.

**App side.** `pimble_api` keeps its own `Tree` (`pimble-api/src/held.rs:31`).
`hold_store` (`api.rs:329`) fetches every document the principal can read, content
included, and keeps it current until the store closes. There is no eviction. The triggers:
- `tags_in`: every Properties open;
- `walk`: the theme picker, references and the rows scan, sheets, MCP;
- query metanodes, which are evaluated on the client over the whole held store;
- `find_anywhere` and `short_name`.

**Totals for Joe's desktop** (counting allocator; RSS is higher):

| holder | what it holds | Joe's three stores |
|---|---|---|
| embedded server | every document, decoded | 288 MB |
| app API cache, after any trigger above | every document, decoded | 288 MB |
| app UI node cache | the encoded document of every row ever loaded | up to 21 MB |
| open editors | rinch's own collab copy of each open note | per open note |
| each `pimble-mcp` that ran a whole-store tool | the API cache again | 265 MB anon seen in one |

On Joe's machine at 14:57 on 2026-12-07, 34 `pimble-mcp` processes were alive (they come and
go with Claude sessions; 28 a few hours later). Most used about 9 MB, but one held 265 MB
anon at that moment. Joe's live app (up three days) moves between 390 and 745 MB RSS,
with another 470–790 MB in swap (sampler in the rinch session's notes). When the API cache
is filled, the two decoded copies come to about 575 MB of requested heap, roughly half of
that total. Whether the live app had filled it was not checked; doing so would mean
attaching to Joe's process.

**After the rinch fixes, yrs is the largest owner.** In the rinch session's synthetic
formatted store, after 200 note opens, live heap is 710 MiB. yrs is 352 MiB of it, rinch
crates 100 MiB, and decoded images 153 MiB.

## 4. Time

**Store open** (`LocalStore::open_in`, warm page cache, three runs each):

| store | open | heap after open |
|---|---|---|
| Apex | 2 ms | 0.75 MB |
| Family Management | 144 / 81 / 77 ms | 112.4 MB |
| Personal | 208 / 191 / 169 ms | 174.8 MB |

Inside the real app (Joe's log, 2026-12-04), opens ran concurrently with index, link and
repair work and took 0.10 s (Apex), 1.15 s (Family Management) and 1.55 s (Personal).

**App start to usable** (Joe's log, 2026-12-04, 0.35.0):

| time | event |
|---|---|
| +34 ms | window built |
| +1.8 s | plugins scanned; the "plugins loaded" mark is at +2.7 s, when the main thread got to it |
| +1.6 to +4.6 s | `pimble-mcp` held port 7462 and was asked to hand over three times, then a probe got no answer and one bind failed |
| +4.6 s | connected |
| +4.9 s | Apex open |
| +5.9 s | Family Management open |
| +6.5 s | Personal open; every saved store open |

Three of the 6.5 seconds were the hand-over from `pimble-mcp`, not Pimble's own work.

**Reconcile** (what a first `syncNodes` or a new replica needs):

| store | every state vector | every diff against an empty state vector |
|---|---|---|
| Personal | 42 KB in 0.36 ms | 14.9 MB in 24 ms |
| Family Management | 18 KB in 0.25 ms | 5.8 MB in 7.8 ms |

The vault link's catch-up calls `doc_diff` on *every* held document at connect, encoding
before checking whether it is ahead (`vault_link.rs:1894`). The state vectors that would
answer most of that cost 42 KB.

**Scale curve** (synthetic stores built through the public API, folders of 100 notes, note
sizes drawn from Joe's real distribution, p50 880 and p90 7,559 characters; plain
paragraphs, so heap per byte is lower than real notes: 6.7 against 9.3):

| notes | variant | disk | open (3 runs) | heap after open | state vectors | full diffs |
|---|---|---|---|---|---|---|
| 1,000 | plain | 4.2 MB | 28 / 26 / 28 ms | 29 MB | 0.8 ms | 8.6 ms |
| 5,000 | plain | 22.6 MB | 154 / 146 / 151 ms | 152 MB | 4.5 ms | 38.9 ms |
| 20,000 | plain | 94.4 MB | 609 / 596 / 585 ms | 631 MB | 17 ms | 153 ms |
| 1,000 | 50 edits each | 6.3 MB | 68 / 63 / 63 ms | 44 MB | 6.8 ms | 15.4 ms |
| 5,000 | 50 edits each | 33.4 MB | 343 / 284 / 314 ms | 231 MB | 32.9 ms | 75.4 ms |
| 20,000 | 50 edits each | 129.9 MB | 1,666 / 1,539 / 1,534 ms | 904 MB | 174 ms | 388 ms |

Everything grows linearly with total content: about 0.03 ms of open time per plain note
(0.08 ms with edit history), and heap at 6.7–7.0 bytes per disk byte for plain text. Real
notes cost far more per note: 232 KB of heap on average (282.5 MB over 1,215 notes; 184 KB
without the two outliers), against 31 KB for a synthetic note. So a person with 20,000 notes
like Joe's would need about 3.5–5 GB *per copy* (a calculation from measured per-note costs,
not a measurement). Time stays under
two seconds at that size; memory is what does not scale.

## 5. Other costs

- **Search index.** 2.3–2.4 times the documents on disk (Personal 34 MB, Family Management
  14 MB). In memory it is small: `pimble_search` was 6–11 MiB of live heap in the rinch
  session's profiles. The native app rebuilds it only when it is missing or its schema
  changed. The browser rebuilds it in memory from every document at **every** open
  (`handler.rs:3511`).
- **Pictures.** Still base64 inside in-process JSON-RPC after PR #10 (only a
  `reserve_exact` changed), and the server reads the whole blob, up to 20 MiB, for each
  3 MiB chunk it serves (`handler.rs:6342-6372`). Before PR #10 this path caused the 6 GB+
  runaway. After it, 69 MiB of `get_blob` buffers were still live at idle in the rich store.
- **The rinch UI** is the rinch session's area. Its measured fixes:
  - before them, a leaf row cost 28 elements and an element about 5.5 KB;
  - rinch #3208–#3211 virtualized the Tree, among other changes;
  - Pimble #11 cut a row from 28 elements to 9: idle 552 → 249 MB.

  Decoded rasters are the next UI cost: a picture is decoded to full-size RGBA, and a
  4000×3000 picture is 48 MB.

# Part 2: design

## Root causes

1. **Every holder decodes every document and keeps it.** The server, the browser's worker,
   the app's API cache and each `pimble-mcp` hold the whole store as live yrs documents,
   with no eviction. Memory is (total content) × (holders) × (12–19).
2. **yrs costs about 470 bytes per struct in memory**, against a compact encoding on disk.
   This is a property of yrs's block store, not of history. We can't change it short of
   changing CRDT libraries (rejected below), but we can choose which documents are decoded.
3. **Reads of structure go through content.** `fields()` walks text for hashtags,
   `Tree::node` encodes the whole document, and listings ship whole documents per row.
   Anything that wants a title, a parent or the tags pays for the content. This is also
   why the app needs a full copy: tags, themes, metanodes and short names have nowhere else
   to read from.
4. **A few writers inflate documents:** a new yrs client for every model edit (+85% heap
   on a note edited 200 times this way), and canvas data inside text documents (the 43.6 MB
   note).
5. **Whole-store passes at connect** (vault `doc_diff` on every document, browser index
   rebuild): small today, linear in content.

## Direction A: the app holds structure, not documents

The app's API cache keeps a structure index, not documents. Listings answer fields without
`content`. Properties tags, themes, query metanodes and short names read the index, and the
server answers what needs content. Fetch documents only for views that show them.

- **Saves:** the second copy, about 288 MB on Joe's desktop, and the same in every
  `pimble-mcp`; the per-row base64 traffic; the per-row node cache's encoded bytes.
- **Costs:** medium. It changes the client API and the RPC (`Node.content` leaves
  listings), and moves query-metanode evaluation to where the index is. It does not touch
  the storage contract.
- **Leaves:** the server's full copy. Memory still grows at 12–19x content.

## Direction B: documents at rest, a derived structure index resident (recommended)

A node's document stays the only CRDT and the only thing anyone writes. The server keeps
in memory:
1. a **structure index** of every document: id, `parent_id`, `placed_under`, children
   order, title, type, tags including text hashtags, `field:*` keys,
   icon/color/background/theme, `deleted_at`, timestamps, `attached_to`, `became`, a
   metanode's viewer and source, the share marker,
   the state vector, and the delete-set digest the convergence reports use;
2. a **bounded cache of decoded documents**: documents open in a view or subscribed,
   documents with unflushed changes (pinned), and recently used ones up to a byte budget.

Like the search index, the structure index is **derived and disposable**. It is updated in
the one place a merge already lands (`apply_node_update_from`, beside the search feed) and
when the folder watch sees a file change. It is never written into a document and never
edited on its own. That keeps it within "Everything is co-editable": it is a read-only
view, not a projection anyone edits, and edits still go only to node documents through
`applyEdit`.

- **Saves:** measured, the index costs 0.30 MB for Personal and 0.27 MB for Family
  Management, against 174.8 and 112.5 MB of documents. Resident memory becomes the index
  plus the working set, independent of store size.
- **Costs:** large. On-demand loads are asynchronous (OPFS in the browser), while today's
  `Tree` and `LocalStore` assume every document is a synchronous lookup away.
- **On-demand latency** (page-cache read plus `NodeDoc::load`): p50 28 µs, p90 273 µs,
  p99 1.56 ms, worst 43.7 ms (`edabbfd5`), about 9–10 ns per disk byte.

### What changes, feature by feature

| feature | needs today | under B |
|---|---|---|
| explorer listings (`get_children`, `getNodes`) | `Tree::node` of each child: whole document encoded | index entries; no content. Fixes the per-row encode now |
| `Tree::repair` / `validate_tree` | `Tree::analyze` reads placement, `attached_to`, tombstone, raw and left children, share claims: **no content** (`tree/shape.rs:80`) | analysis over the index; the edits repair makes load only the documents they touch. The index must be an exact function of those fields, so repair stays deterministic and the convergence seeds (`three_replicas_converge`) still pass. Gate it on that test |
| partial replicas, scope sets, `Reach` | tree shape per scope root | index; unchanged rules |
| move, transplant | `move_or_transplant`, `take_cutting`, `plant` over a subtree | load the subtree's documents for the operation (bounded by the subtree), as a transplant already reads them |
| mounts | the mount node's fields | index |
| query metanodes | the client's whole held store; text only when a condition asks (`matching.rs:130`) | conditions on fields and tags run over the index; text conditions go to the search index or load matches on demand. The search index lags
by its 2 s debounce and stems words, while today's match is exact, so that would change
what matches (D5). Where they run (server or client over a replicated index) is a design choice; a read-only listing is fine under the rule |
| `tags_in`, themes, short names, Recently Deleted, `documents_under`, `roots_above`, `attachments_of`, notice watches | scans of every document | index. A theme node's own data is a small document, loaded on demand |
| `syncNodes`, plain link reconcile | every state vector, then diffs | state vectors from the index; load only documents whose vectors differ. A reconnect between synced servers loads nothing |
| vault link catch-up, convergence reports | `doc_diff` of every document; state vector and digest | compare against `sync-state.json`'s known vectors first; load only what is ahead. This fix is worth doing now, under any direction |
| flush | read, merge, write of a resident document | unchanged for cached documents; an evicted document has nothing to flush (dirty documents are pinned) |
| search backfill | `get_node` → `save()` of every document | stream: load, index, drop. The browser should persist its index in OPFS instead of rebuilding it at every open |
| backlinks re-check | decoded `links()` of each hit | load the hits (few) |
| live editing, presence | the document resident while open | pinned while any view, subscription or link holds it |
| browser worker | same server over OPFS | same code. OPFS reads are async, which is why the cache API must be async on both targets |
| merging a remote update into an evicted document | `apply_node_update_from` and `derive_changes` need the document before the merge | load on demand; a busy sync link touching many unopened documents churns the cache, so the budget and the link's batching need measuring in Step 2 |
| plugin viewers (kanban, todo, timeline) | children's data and text through the app's listings | the viewer asks for the documents it shows; listings without content (D3) change their API |
| sheets' `rows_pointing_here`, references | `walk` of every document's data | needs its own derived entry (rows that point at a node), or a search-index field. **Open design point** |

The hard part is not any one row of this table. It is the **async document access**: today a
`Tree` method can look at any document synchronously, and the server's handlers lean on
that. B needs a document cache with async `get` in front of every operation that needs
content, and operations that need several documents (transplant, repair edits) must gather
them first.

### Persisted or rebuilt index

- **Rebuilt at open:** stream every file, decode, derive the entry, drop the document. It
  costs what open costs today in time (0.03–0.08 ms per note, 0.6–1.5 s at 20,000 notes)
  but none of the memory. Peak memory stays one document.
- **Persisted** (like the search index: `index/structure` beside `index/rhypedb`, with a
  hash per document): open becomes proportional to what changed since the last run, and a
  missing or stale index is simply rebuilt.

Recommendation: rebuild at open first. It is simpler, has nothing to go stale, and is fast
enough at Joe's scale. Persist when open time matters. **Joe's call** (D2).

## Direction C: shrink documents (compaction, representation)

- **History compaction** (an epoch reset to a fresh projection) saves 0.5–7% of memory on
  Joe's stores (measured above). It also cannot be done safely within the rules. A reset
  replaces a document's identity for every replica. An edit made concurrently on the old
  epoch must either be lost or be rebased by the device doing the reset, which is "one
  device interpreting another's edits". Not recommended.
- **Targeted fixes that do pay:**
  1. *One client per held document.* Markdown-level edits (MCP, CLI) should keep
     one `CollabSession` per held document instead of opening one per edit. That gives
     +85% heap back on documents edited many times this way. It is an engineering fix,
     with one safety rule: a client id is never shared between processes or reused across
     a reload.
  2. *Canvas data out of text documents' history.* The 43.6 MB note is in-text canvas data.
     Painting already has Flatten Layer. If flattened pixels became a blob (as pictures
     are) referenced from the canvas, rather than yrs content, the document would carry a
     reference and not the pixels or their tombstones. This needs a look at what the 5.9 MB
     `data` root actually holds. That was not inspected, because it is private data.
     It depends on blobs replicating (images waves 2–3): today blobs stay on the device, so
     moving canvas pixels into them would stop canvas content from syncing.
     **Open; worth its own short study.**
- **A different CRDT library.** yrs's 470 B per struct is the floor of everything above.
  Changing it would mean re-engineering rinch's collab layer, every document and the
  migration. Rejected: B removes most of the cost without it.

## Recommendation

Do B, in two steps. Step 1 also delivers A.

**Step 1: the structure index, and every structure reader on it.** No residency change yet.
- Add the derived index to the server, built at open from the documents it already
  decodes, and maintained on merge.
- Listings answer index entries without content. `fields()`'s hashtags come from the
  index, and `Tree::node` stops calling `save()` per row.
- `Tree::analyze` reads the index, gated on the convergence seeds.
- The client's `pimble_api` holds index entries, not documents. `tags_in`, themes, short
  names and query metanodes' field and tag conditions read it.
- The vault link compares state vectors before encoding diffs.
- Measured target: the app's second copy goes (about 288 MB on Joe's desktop, the same in
  each `pimble-mcp`); listings stop shipping documents.

**Step 2: documents at rest on the server.**
- Add an async document cache: pinned while open, subscribed or dirty; otherwise LRU to a
  byte budget.
- Store open becomes a streaming pass that keeps only the index.
- Move each remaining full-tree reader (table above) onto the cache, and drop the browser's
  per-open search rebuild.
- Target: resident memory is the index plus the working set. Personal goes from 174.8 MB
  to under 1 MB plus whatever is open.

**Alongside, small and independent:**
- one client per held document for model edits;
- the canvas-data study;
- a binary path for blobs (no base64, no whole-file read per chunk);
- `pimble-mcp` lifetime: 34 live processes, and the 3-second port hand-over at app start.

Step 1 changes no storage and is worth doing even if Step 2 waits. Step 2 changes the
storage and residency contract. That is the decision below.

# Part 3: decisions for Joe

**Approved by Joe, 2026-12-07** (all as recommended below):
- D1: direction B, in Step 1 then Step 2.
- D2: the index is rebuilt at open first.
- D3: listings drop `Node.content`.
- D4: hashtags are index data only.
- D5: query metanodes run on the server over its index, and text conditions keep today's
  exact match by loading candidates; no change in what matches.
- D6: the memory budget is set from Step 2's measurements.
- D7: no history compaction.

Order: the shared MCP host (`docs/MCP_CONTRACT.md`, "One MCP for every agent") lands first,
then Step 1. Until Step 1 lands, that host keeps one full `pimble_api` copy per agent inside
the app's own process. Step 1 shrinks those copies to index entries.

1. **D1, direction.** Approve documents at rest with a derived resident structure index
   (B) as the target, reached through Step 1 and then Step 2. Alternatives: A only, or
   nothing beyond the targeted fixes.
2. **D2, the index on disk.** Rebuild it at open (recommended first) or persist it
   beside the search index.
3. **D3, the wire.** Listings stop carrying `Node.content`, and a client asks for a
   document when it shows one. This changes `docs/API_CONTRACT.md` and every client: the
   app, the web app, MCP, the CLI and plugins through the app's API.
4. **D4, hashtags.** Keep text hashtags as derived index data (recommended), not as
   stored keys in the `node` root. An earlier suggestion in the master session stored them
   in the document. A value derived from text and written back into the CRDT can disagree
   with the merged text after concurrent edits, which "Everything is co-editable" rules out.
5. **D5, query metanodes.** Evaluate them on the server over its index, or on the client
   over a replicated read-only index; and whether text conditions may use the search index
   (2 s behind, stemmed) or must keep today's exact match by loading candidates.
6. **D6, a memory budget** for decoded documents (Step 2), and whether it is a setting.
7. **D7, no history compaction.** Confirm that epoch resets are off the table, and that
   canvas data moving out of text documents is the path for the pathological cases.
