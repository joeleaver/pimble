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

# Step 1, measured (2026-12-09)

Step 1 is the structure index (`docs/STRUCTURE_INDEX_CONTRACT.md`, waves 0 to 5). These
are the measurements its section 10 asks for, taken on branch `structure-index/wave5`
(wave 5 units 1 to 4, `c6e0aef`). A target missed is reported as missed.

**How.** `crates/pimble-server/examples/index_memory.rs` (`cargo run -p pimble-server
--release --example index_memory -- <copy of a store>`), on fresh copies of the study's
stores (Personal now holds 663 documents, Family Management 638). Heap is counted by a
global allocator, as the study's harness counted. The example times `LocalStore::open_in`
three times, measures what `Tree::from_docs` adds over the documents it is handed (the
index alone), replays an edit stream (every live note gets a typed line with a hashtag, a
rename and a tag set, each merged into the tree and into a twin document; the refresh is
the difference), then runs an in-process server and a `Pimble` over `RpcBackend`. "Before"
for open time is release 0.35.0 (`41f68f5`, the study's base) timed on the same copies in
the same session. The machine is shared; timings vary between runs, and two runs are
reported where they differ.

| measure | before | target | Personal | Family Management | |
|---|---|---|---|---|---|
| server: index bytes | none | under 0.5 MB for Personal | 0.877 MB (1,387 B per document) | 0.835 MB (1,372 B per document) | missed |
| server: `open_in`, three runs | 142 / 107 / 111 ms; Family 67 / 57 / 51 ms | within 10% of before | 544 / 498 / 489 ms | 294 / 282 / 265 ms | missed |
| server: index refresh per merge, p95 | none | under 50 µs | 665 µs (619 µs in a second run) | 512 µs (467 µs) | missed |
| of which a typed line, p95 (median) | | | 1,775 µs (130 µs) | 1,675 µs (144 µs) | |
| of which a rename / a tag set, p95 | | | 4.2 µs / 2.3 µs | 5.0 µs / 2.0 µs | met |
| client: `Pimble` heap after `tags_in`, `walk`, one metanode | 174.8 MB / 112.5 MB (the documents) | under 2 MB per store | 1.76 MB freed when the `Pimble` is dropped; 2.76 MB above idle for the whole process | 1.66 MB freed; 1.68 MB above idle | met, by what the `Pimble` frees |
| `listEntries` on the largest folder | 6.5 MB of base64 (`getChildren`) | under 64 KB | 8.9 KB (folder of `edabbfd5`, 11 children; `getChildren` of it: 8,707 KB) | 59.1 KB (112 children, the most of any folder; `getChildren`: 2,707 KB) | met |

- **Index bytes.** The study's 464 B per note counted the node fields. An entry also holds
  the encoded state vector, the stored children list, the ids that left it, the first line,
  and its place in the index's maps (entries and attachments by host). Which part costs
  what was not measured.
- **Open time and refresh: one cause.** An entry's content parts (`text_tags` and
  `first_line`) each read the note's whole text, so their cost grows with the note.
  Deriving every entry at open took 384 ms for Personal's 663 documents (median 130 µs,
  p95 1.6 ms, max 72 ms on one document) and 247 ms for Family's 638, which accounts for
  nearly all of the open time added since 0.35.0. A merge that changes only the `node`
  root refreshes in 2 to 5 µs at p95; a typed line re-reads the whole text. Meeting both
  targets means deriving those two parts without reading the whole text; wave 5 does not
  do that.
- **Client heap.** The process figure includes the server's side of the connection, which
  the `Pimble` does not hold; what dropping the `Pimble` frees is what it held. Neither
  store copy has a query metanode, so `matchNodes` was not exercised here: Personal ran a
  metanode whose source is its children ("Board"), Family Management has no metanode.

**The MCP**, measured on a test instance: a release build, its own port (7473), scratch
XDG directories, copies of two stores. Footprint is `RssAnon` plus `VmSwap` of the app
process, which hosts the shared MCP. Each run was a new MCP session of the same agent.

| step | before (develop `d301f41`) | after (this branch) |
|---|---|---|
| idle | 596 MB | 448.3 MB |
| `list_children` depth 6 on two stores | 872 MB (+276 MB) | 455.1 MB (+6.8 MB) |
| `get_node` on 150 distinct notes | | 474.3 MB; 465.1 MB after `malloc_trim` |
| 400 distinct notes read twice, then trim | | 502.4 MB |
| two more identical runs | | 502.6 MB, 502.4 MB |

The idle baselines differ because `develop` changed in between (the picture memory work),
so compare the deltas. Section 10's target was under 20 MB above idle: the whole-store
walk meets it (+6.8 MB). Reading the content of 400 distinct notes plateaus at about
+54 MB above idle; it is bounded (more runs of the same reads do not grow it), not under
20 MB.

**Not measured here:** the vault link's reconnect (wave 0 tests that a synced reconnect
encodes no diffs, but it was not measured on Personal), and the app's RSS after
Properties, the theme picker and a query metanode.

# Step 2, measured (2026-12-10)

Step 2 is documents at rest (`docs/DOCS_AT_REST_CONTRACT.md`): the server keeps the
structure index and at most 2 MiB of decoded documents beside what is open or dirty. These
are the measurements its section 10 asks for, taken on branch `claude/docs-at-rest-825c0d`
(`336ec9e`, built in a clean worktree) against `develop` at `3ffa02e` (Step 1 merged).

**How.** Each build ran as a test instance: a release build, its own port, scratch XDG
directories, fresh copies of Personal (696 documents) and Family Management (638) for every
run, `sync.json` and `index/` left out of the copies (the search index rebuilt, semantic
included). Footprint is `RssAnon` plus `VmSwap` of the app process; "idle" is after the CPU
stayed under 3% of a core for 15 s. One MCP session of one agent (editor on both stores, over
`/mcp`) walked both stores with `list_children` (Personal child by child, depth 5, because a
mount into a store the agent has no grant for refuses the whole walk; that mount's subtree
was skipped in both builds), then read the same 400 notes (200 per store) with `get_node`
twice, then appended a line to 10 notes none of those reads touched. Each step was read 3 s
after it ended. Two runs per build; both are reported.

| step | before (`3ffa02e`), runs 1 / 2 | after (`336ec9e`), runs 1 / 2 |
|---|---|---|
| idle, both stores open | 505.7 / 491.9 MB | 192.0 / 210.6 MB |
| `list_children` walk of both stores | 509.4 / 498.1 MB | 197.5 / 216.7 MB |
| `get_node` on 400 distinct notes | 573.8 / 538.9 MB | 263.4 / 279.6 MB |
| the same 400 again | 603.1 / 576.6 MB | 233.1 / 246.2 MB |
| append to 10 notes | 549.5 / 555.2 MB | 274.7 / 264.9 MB |
| idle again | 549.2 / 554.8 MB | 234.7 / 249.2 MB |
| peak resident (`VmHWM`, file pages included) for the whole run | 853.4 / 917.9 MB | 547.7 / 583.9 MB |
| store open, both stores in parallel (log: "Opening store at" to the last "Opened local store") | 1,255 / 829 ms | 810 / 716 ms |
| store open, Family Management alone | 285 ms | 264 ms |
| first edit, a note at rest (the `append` call's round trip) | 2.7 / 2.3 ms | 2.9 / 2.6 ms |
| the 10 edits, fastest to slowest | 1.0 to 6.0 / 1.0 to 6.9 ms | 1.2 to 8.9 / 1.3 to 9.8 ms |

**A full reconcile.** A test instance holding only Family Management took Personal as a
replica (`add-remote-store`) from a `pimble-cli server` on another loopback port holding a
copy of it; footprint sampled every 50 ms. One run per build.

| | before | after |
|---|---|---|
| idle, Family Management only | 290.2 MB | 160.8 MB |
| peak during the reconcile and the replica's search backfill | 853.5 MB | 598.7 MB |
| idle after (Personal now open as a replica) | 588.3 MB | 329.0 MB |
| time to `Synced` (701 documents in the replica) | 6.4 s | 6.5 s |

- **Idle** fell by about 300 MB with both stores open: 492 to 506 MB before, 192 to 211 MB
  after. Section 10's target ("the index plus what is open") was read as the drop; what of
  the 192 MB is the index, the search databases, the embedding model and the UI was not
  split out here.
- **An agent's reads** rise and fall back: 400 notes read twice leave the after build 41 and
  36 MB above idle, against 97 and 85 MB before; the documents woken go back to rest under
  the budget, and what remains above idle was not attributed.
- **Edits** cost what they did: the first edit of a note at rest is within a few tenths of
  a millisecond of the same edit before; the slowest of the ten (the same note in all four
  runs) is a few milliseconds slower.
- **The reconcile** peaks 255 MB lower, and the peak includes the replica's search
  backfill, which this method does not separate from the merge. After it settles, Personal
  as a replica sits 168 MB above the Family-only idle, more than Personal adds when it opens
  from its folder (about 30 to 50 MB); whether that is held allocator memory after the burst
  or documents still resident was not measured.

**Not measured here:** `StoreManager::resident_footprint` (no log line or RPC exposes it in
the app), memory after `malloc_trim`, Joe's third store (Apex), notes opened and typed in
panes rather than edited through the MCP, the vault link's reconnect and reconcile (both
runs were plain links), and the reconcile's peak split between the merge and the search
backfill.

# Startup, measured (2026-12-10)

Joe's installed 0.37.1 reached 808 MB resident (`VmHWM`) in its first minute and settled at
450 to 470 MB (`RssAnon` 270 MB, file pages 180 MB), against the 192 to 211 MB of "Step 2,
measured". This section finds where that came from.

**How.** Each run was a test instance of a release build: its own port (`127.0.0.1:7473`),
scratch data, config, state and cache directories, fresh copies of all three of Joe's stores
(Personal 55 MB, Family Management 13 MB, Apex 184 KB) with `sync.json` left out (no links, no
relay face, signed out), their search indexes copied in (nothing rebuilt), a pane restored on a
Personal note, and the bundled plugins (kanban, timeline and todo viewers, about 8 MB of
WebAssembly each). `VmRSS`, `RssAnon`, `VmSwap` and `VmHWM` were sampled every 150 ms from
launch and lined up with the log. Footprint is `RssAnon` plus `VmSwap` (the machine swaps
under load, so `RssAnon` alone undercounts); "settled" is the average of the last 30 samples.
"cache" means the compiled-plugin cache (`.cwasm`, `docs/STARTUP_CONTRACT.md`) held Joe's
compiled modules; "no cache" means it was empty, so each plugin was compiled at start.

## What drove the peak: compiling plugins in the app

wasmtime compiles a module with Cranelift on several threads at once. Measured with
`cargo run --release -p pimble-plugin-host --features wasm-host --example compile_memory`
on the three viewers:

| | footprint |
|---|---|
| peak while compiling the three in the process | 257 MB |
| the three held, after `malloc_trim` | 140 MB |
| the three dropped, after `malloc_trim` | 81.5 MB (never returned) |
| the same, `parallel_compilation(false)` (3.2 s a module, not 0.6 s) | 5.1 MB |
| each loaded from the cache (`Module::deserialize_file`, mapped) | about 0.5 MB anonymous, 9 MB of file pages |

So a compile costs about 125 MB while it runs and leaves about 80 MB behind for good: memory
the parallel compile's threads freed into arenas glibc cannot give back. The app compiles a
plugin whenever the cache misses: on a first start, after a plugin update from the library
(a new module), and after a Pimble update (a new engine compatibility hash). Joe's peak was a
library update: three viewers updated at once, three compiles in parallel.

**The fix** (`wasmtime_engine::compiled`): a missing module is compiled by a child process,
the program itself started again as `pimble --compile-plugin <out>` with the module on its
standard input (`Engine::precompile_module`, written atomically), and the parent maps what
the child wrote, as it does any cached module. The compiler's memory lives and dies with the
child. A module wasmtime refuses is refused with the same sentence as before; if the child
cannot run or dies, the parent compiles in its own process as before and says so in the log.
`pimble` and `pimble-mcp` both serve the flag first thing in `main`.

| | before (`7e7fe70`) | after |
|---|---|---|
| library update of the three viewers, peak resident (`VmHWM`) | 803 MB | 417 MB |
| the same, peak footprint | 637 MB (at 29.6 s, during the update) | 254 MB (at 2 s, store open; the update adds nothing) |
| the same, settled after 60 s | 223 MB | 129 MB |
| a compile, wall time | 1.5 to 2.1 s (three in parallel) | 0.8 to 1.1 s each, in a process of its own |
| start with an empty plugin cache, peak resident | 587 MB | 417 MB (the update run above starts with it empty) |
| start with an empty plugin cache, peak footprint / settled | 416 to 420 / 263 to 265 MB | 254 / 129 MB |

The library-update repro installs ABI-7 builds of the three viewers first, so the library
offers each an update at start, as Joe's 0.37.1 saw.

**The "four reloads"** in Joe's log were not four compiles. Every rescan of the plugin folder
(the update's own rescan, then the file watcher's) handed each plugin to the registry, and
`Registry::take` logged "loaded from" each time, though the folder scan keeps a loaded
plugin by length and modification time and compiles nothing again. Loading is now logged where
it happens (`registry::log_load`), once per load.

## The rest of the start (after the fix, cache present)

| run | `VmHWM` | peak footprint | settled |
|---|---|---|---|
| all three stores | 406 to 417 MB | 248 to 254 MB | 129 to 132 MB |
| all three, `--cpu` | 373 MB | 240 MB | 132 MB |
| all three, no plugins | 417 MB | 262 MB | 130 MB |
| Personal only | 427 MB | 261 MB | 127 MB |
| Family Management only | 282 MB | 124 MB | 115 MB |
| Apex only | 266 MB | 113 MB | 109 MB |

(`--cpu` and no plugins were run on 0.37.1 with the cache present, where the plugins compile
nothing; the after build matches it there.)

- **The GPU** costs file pages, not anonymous memory: `--cpu` has the same footprint and about
  60 MB fewer file pages (mesa and the driver's libraries).
- **The rest of the peak is Personal opening**: its documents' entries streamed in (footprint
  112 to 191 MB over 1.6 s), then the embedding model, its HNSW graph (4,945 vectors) and the
  restored pane (to 261 MB). It plateaus until about 10.7 s after launch and falls to 127 MB
  at once: the app's 10 s `malloc_trim` (`spawn_memory_trimmer`) handing back what the open
  freed. It is a burst of freed memory, not data kept.
- **Settled** at about 130 MB with three stores, in line with Step 2's 192 to 211 MB, which
  also held one agent's MCP session and rebuilt both indexes.

## Joe's 808 / 470 MB, accounted for

- **808 MB peak**: the library update compiling three viewers at once (637 MB footprint in the
  repro, 803 MB `VmHWM`).
- **270 MB `RssAnon` settled, against about 130**: about 80 MB is the compiles' residue, plus
  the modules' code when compiled in the process (about 20 MB each before the next start maps
  them); the rest is what this method leaves out: his relay face and vault links (signed out
  here), MCP sessions, and the notes he opened. His relay twins hold 65 MB (Personal) and
  18 MB (Family Management); the relay face keeps their snapshots (6.6 MB and 15 KB) and reads
  the logs document by document.
- **180 MB of file pages** are the binary, the GPU stack, the mapped `.cwasm` modules and the
  stores' indexes; the kernel drops them under pressure, and `RssAnon` plus `VmSwap` is the
  number to compare.
- **Step 2's 192 to 211 MB** is comparable with the cached start here: its harness used the
  compiled-plugin cache in Joe's home, so it never compiled a plugin, which is what drove his
  peak.

**Not measured here:** the relay face and vault links (they need the signed-in account), the
cache directory's growth (a `.cwasm` per module and engine, never pruned; 250 MB on Joe's
disk), and the second mapping of each module that the MCP's plugin tools make.

# Plugins compiled by Winch, measured (2026-12-10)

Joe asked why the app compiles plugins at all. One option was wasmtime's Winch, a single-pass
baseline compiler that compiles faster than Cranelift and makes slower code. The bar for
switching to it was a compile cost of a few MB and well under a second per viewer, with no
runtime cost the UI shows. If it met that, the child process above would no longer be needed.
**Winch does not meet the bar, and the engine stays on Cranelift.** Its compile is fast, but
it costs as much memory as Cranelift's, because the memory isn't spent in the code generator.

**How.** wasmtime 47.0.4 on x86_64 Linux (32 threads), the three viewers built from `plugins/`
(kanban 8.4 MB, timeline 8.7 MB, todo 8.2 MB of WebAssembly; about 13,000 functions, 4 MB of
code, 2 MB of data and 2.4 MB of names each). For the measurements only, the engine's
`Config` was switched by an environment variable to `Strategy::Winch` (wasmtime's `winch`
feature) and to `parallel_compilation(false)`. That switch is not in the tree.
- **Compile:** `compile_memory` (above), one process per setting, compiled in the process with
  an empty cache. "Peak" is `VmHWM`, which includes the example's own serialize, write and map
  of each compiled copy.
- **Where the memory goes:** heaptrack on a Winch serial compile of the kanban viewer.
- **Runtime:** `tests/viewer_runtime.rs` (`--ignored`). It mounts each viewer over a real
  in-process server holding about 300 nodes: six columns of 50 cards (40 for the todo list),
  every fifth card with two subtasks, and the timeline's cards dated. It times only the time
  spent in the plugin: the mount (loading the cached module included), every answer handed to
  it, and 40 clicks on items. The server's time is not counted. Two runs per compiler, both with the
  compiled module already in the cache.

## Compile

| | time a module | peak, first module | peak, all three | anon, three held (trimmed) | anon, three dropped (trimmed) |
|---|---|---|---|---|---|
| Cranelift, parallel (today) | 0.4 s | 206 MB | 236 MB | 83 MB | 82 MB |
| Cranelift, serial | 2.9 to 3.2 s | 171 MB | 189 MB | 7 MB | 5 MB |
| Winch, parallel | 0.1 to 0.2 s | 201 MB | 241 MB | 48 MB | 46 MB |
| Winch, serial | 0.4 to 0.5 s | 192 MB | 225 MB | 7 MB | 5 MB |

- **Time:** Winch compiles a viewer 6 to 7 times faster than Cranelift on one thread (0.5 s
  against 3.1 s), and 2 to 4 times faster in parallel.
- **Peak memory doesn't move.** It is 171 to 206 MB for the first module either way: Winch
  192 MB serial and 201 MB parallel, Cranelift 171 MB serial and 206 MB parallel. Run serially,
  Winch peaks about 20 MB *above* Cranelift. heaptrack's peak heap
  for the Winch serial compile is 161 MB, and most of it is held until the module is linked:
  - 56 MB is Winch's output for each of the 12,990 functions;
  - 45 MB is their machine-code buffers (cranelift-codegen's `MachBuffer`, which Winch shares);
  - 12 MB is wasmtime-cranelift's `InliningCompiler::finish_compiling`, which runs even under
    Winch;
  - 8 MB is the module read in;
  - 7 MB is the address maps.

  wasmtime compiles every function and keeps every result until it links the module. That is
  the cost, and it is the same whichever compiler generates the code.
- **The memory left behind comes from the threads, not the compiler.** Compiled serially,
  either compiler leaves about 5 MB. Compiled in parallel, Cranelift leaves 82 MB and Winch 46 MB,
  freed into glibc arenas that are never returned. This is what #50's child process removes.
- **Winch's code is a third larger:** 25 to 27 MB per cached `.cwasm` against 19 to 20 MB. The
  app maps these as file pages.

## Runtime

| viewer (items) | first render, Cranelift | first render, Winch | click median, Cranelift | click median, Winch | click max, Winch |
|---|---|---|---|---|---|
| kanban (300 cards) | 39 to 41 ms | 53 to 55 ms | 1.6 ms | 2.2 to 2.3 ms | 3.3 ms |
| timeline (300 items) | 36 to 38 ms | 58 ms | 1.6 to 1.7 ms | 2.4 ms | 4.8 ms |
| todo (246 rows) | 102 ms | 127 to 129 ms | 1.5 ms | 2.2 ms | 3.2 ms |

"First render" includes loading the cached module and instantiating it, so part of Winch's
extra time there may be loading its larger `.cwasm`. A click is timed only for its synchronous
part: the event and the ops the plugin writes before it returns. Anything it draws after an API
answer comes back is not counted.

Winch's code runs 1.25 to 1.6 times slower. A click stays imperceptible, about 2 ms. A first
render takes about 15 to 27 ms longer.

## Support

- **WebAssembly features.** The viewers use the MVP plus bulk memory (`memory.copy` and
  `memory.fill`), sign extension, saturating conversions, multi-value, mutable globals and
  reference types (the viewers don't validate without them). They use no SIMD. Winch 47 refuses
  only GC, function references, relaxed SIMD, tail calls, exceptions, stack switching and async
  components, so all three viewers compiled and ran under it, and the runtime test passed.
- **Targets.** x86_64 Linux was measured. x86_64 Windows is supported in Winch's source (the
  fastcall ABI and Windows unwind information), but it wasn't run. aarch64 has a Winch backend,
  which wasn't checked.

## Decision

Winch fixes the compile time, but not the compile memory: its peak is 192 to 201 MB, not a few MB.
Switching would not let us remove the child process. Its only effect would be faster compiles
on a cache miss (a first start, a plugin update, a Pimble update), paid for with slower viewers
and larger cached modules on every run. So the engine stays on Cranelift, and the child process
stays.

Ways to go further, not built (Joe's call):
- **The compiler child compiles serially.** It peaks at about 170 MB instead of 206 MB, in a
  process that exits anyway, but takes 3 s per viewer instead of 0.4 s.
- **Ship precompiled, signed `.cwasm` modules from the library.** Nothing is compiled on the
  device, but each build is tied to the wasmtime version and engine configuration, and a
  module is not verified when it is loaded.

# Smaller plugins, measured (2026-12-10)

The Winch study found the cost of compiling a viewer is its function count: about 13,000
functions per viewer, and a compile peak near 200 MB. Joe agreed to make the viewers smaller.
They are now about 4,000 functions and 3.1 to 3.4 MB each, from 12,600 to 13,300 functions
and 7.8 to 8.3 MB. That is two source fixes plus binaryen's `wasm-opt -Oz` in the build.

## Where the size came from

Measured on the kanban viewer as `cargo build --release` made it (8,400,817 bytes, 12,974
functions). Attribution used a dominator tree over the module's call graph, with indirect
calls resolved through the vtables in its data segment. A function belongs to the export or
function that alone reaches it.

- **The names section: 2.38 MB, 28% of the file.** Function names for debuggers. Nothing
  Pimble logs reads them: the host logs a trap's kind, and the SDK's panic hook logs the
  panic's message and place.
- **Read-only data: 2.0 MB.** About 940 KB is every Tabler icon's SVG path
  (`pimble_ui::appearance::icon_by_name`, `ALL_ICONS`). It stays, because a node's icon may be
  any Tabler name and the viewers draw nodes' icons. About 500 KB was Unicode tables for
  `regex` and `idna`, pulled in by the Markdown path below.
- **`pimble_api::recipes::document` held 2,423 functions.** The viewers create empty notes
  with it, but it always went through `document_from_markdown`: the Markdown reader
  (pulldown-cmark), the editor schema, `regex` and its Unicode tables. Fix: `document(title)`
  is now its own recipe, an empty document with no content. `document_from_markdown` is the
  Markdown one, and it answers `document` for empty Markdown. The app, the MCP and the
  viewers call whichever they mean.
- **The kanban viewer decoded each lane's document to get its entry.** That took about 900
  functions (`pimble_crdt::entry_of_node`, yrs decoding). Its lanes' entries were already in
  the forest it had read, so it takes them from there now.
- **Decoding the API's answers: about 1,900 functions.** These are serde's buffering of the
  internally tagged `ApiReply` (`#[serde(tag = "reply")]`) and the deserializers of every type
  an answer can carry (nodes, metanodes, errors, dates, URLs with `idna`). It is the breadth of
  the ABI, so it stays. One experiment made `ApiReply` externally tagged, and that saved 534
  functions (6%) in the kanban viewer. It changes the ABI, so it wasn't done (Joe's call; it
  would go with the next ABI bump).
- **yrs's own commit and apply** stay, because the viewers write edits as yrs updates.
- **What a plugin starts with:** `hello-viewer`, which draws one line, has 6,797 functions
  before wasm-opt (the SDK, rinch's DOM, serde_json, the ABI types). After wasm-opt it is
  1.7 MB.

## The build

Every plugin now goes through `scripts/plugins/build.sh`. It runs cargo's release build for
`wasm32-wasip1`, then binaryen `wasm-opt -Oz` over each module, written to
`plugins/target/wasm32-wasip1/optimized/`. The wasm-opt is binaryen `version_133`, fetched
and checked against pinned sha256s by `scripts/plugins/wasm-opt.sh`, into the user's cache.
`install.sh`, the Release workflow's library and the host's tests all take their modules
from there. wasm-opt inlines and merges cargo's many small functions and drops the names
section. The custom sections Pimble reads (`pimble-guide`) are kept.

Rust's `opt-level` and wasm-opt's level were tried together. Sizes are in bytes and functions,
for the kanban viewer after the two fixes. "Serial" is the compile on one thread.

| build | file | functions | serial compile | serial peak over start | parallel peak over start | compiled copy |
|---|---|---|---|---|---|---|
| `s` (as before), no wasm-opt | 5.47 MB | 8,323 | 1.82 s | 99.7 MB | 125 MB | 11.5 MB |
| `s`, `-Oz` (chosen) | 3.39 MB | 3,965 | 1.41 s | 66.6 MB | 132 MB | 7.7 MB |
| `s`, `-O3` | 3.46 MB | 3,742 | 1.46 s | 67.1 MB | 139 MB | 7.9 MB |
| `z`, `-Oz` | 3.10 MB | 5,439 | 1.24 s | 71.4 MB | 124 MB | 7.4 MB |
| `3`, `-Oz` | 3.84 MB | 2,858 | 1.76 s | 68.8 MB | 181 MB | 8.8 MB |

`opt-level = "s"` with `-Oz` gives the lowest serial peak and nearly the fewest functions, so
the profile stays as it was.

## Before and after

Measured with `cargo run --release -p pimble-plugin-host --features wasm-host --example
compile_cost -- [--serial] <module.wasm>`. It compiles one module with the app's engine
configuration and the app's allocator tuning, and reads the process's peak (VmHWM). "Before"
is this change's base, 3c56f3c. The parallel figure is wasmtime's default, which is what the compiler
child process runs.

| viewer | file | functions | serial compile | serial peak over start | parallel compile | parallel peak over start | compiled copy |
|---|---|---|---|---|---|---|---|
| kanban, before | 8.40 MB | 12,974 | 3.12 s | 153 MB | 0.38 to 0.40 s | 199 to 201 MB | 18.7 MB |
| kanban, after | 3.39 MB | 3,965 | 1.44 s | 66 MB | 0.16 to 0.18 s | 140 to 143 MB | 7.7 MB |
| timeline, before | 8.71 MB | 13,318 | 3.19 s | 157 MB | 0.38 to 0.41 s | 199 MB | 19.4 MB |
| timeline, after | 3.61 MB | 4,222 | 1.54 s | 73 MB | 0.18 s | 154 to 157 MB | 8.4 MB |
| todo, before | 8.19 MB | 12,604 | 2.87 s | 149 MB | 0.38 to 0.40 s | 192 to 193 MB | 18.1 MB |
| todo, after | 3.29 MB | 3,776 | 1.37 s | 64 MB | 0.16 s | 128 to 130 MB | 7.4 MB |

- **Functions fell by 70%, and the file by 60%.** The two source fixes took the kanban viewer
  from 12,974 to 8,323 functions, and wasm-opt took it to 3,965.
- **Compiling on one thread now peaks at under half** (153 → 66 MB) and takes under half the
  time. The cached compiled module is 60% smaller, and the app maps it on every start.
- **The parallel peak fell less** (about 200 → 130 to 157 MB). wasm-opt's inlining makes fewer
  but larger functions, and a parallel compile holds the largest functions on many threads at
  once. This peak is paid in the compiler child process, which exits when it's done.

## Runtime

`tests/viewer_runtime.rs`, three runs each with one cache. The first run compiles, and later
runs load from the cache.

| viewer (items) | first render, compiling, before → after | first render, cached, before → after | click median, before → after |
|---|---|---|---|
| kanban (300) | 316 → 162 ms | 37 to 38 → 34 to 35 ms | 1.55 → 1.44 ms |
| timeline (300) | 315 → 177 ms | 33 to 34 → 32 ms | 1.64 → 1.54 ms |
| todo (246) | 363 → 218 ms | 94 to 101 → 92 to 94 ms | 1.52 → 1.36 ms |

Nothing got slower. A click is 5 to 10% faster, and a first render that has to compile takes
about 150 ms less.

## Still possible (not done)

Both were done in plugin ABI 9: see "Plugin ABI 9, measured" below.

- `ApiReply` externally tagged, at the next ABI bump: about 6% fewer functions.
- The Tabler icon table (940 KB of data) could be sent by the host instead of compiled into
  every plugin. That needs an ABI call.

# Plugin ABI 9, measured (2026-12-11)

The two cuts "Smaller plugins" left for the next ABI change, approved by Joe, are plugin ABI 9
(docs/PLUGINS_CONTRACT.md, "ABI 9").

- **`ApiReply` and `ErrorWire` are externally tagged.** serde reads an internally tagged enum
  by first buffering the whole message into its own `Content` tree, then reading the variant
  from that, so every type a reply can carry gets a second deserializer. With an external tag
  the variant is read first and straight from the bytes.
- **Icons come from the host.** `pimble_ui`'s Tabler table is its `icon-table` feature, on in
  the app and off in the plugin SDK. A plugin asks the host for an icon by name
  (`Query::Icon` through the existing `pimble_query` import) once per name and keeps the
  answer. The host answers from the app's table.

## Each cut alone

The kanban viewer, built from this branch with one cut taken out at a time. "Before
wasm-opt" is cargo's release build; the rest is after `wasm-opt -Oz`. Functions are the
module's own (its function section).

| kanban viewer | before wasm-opt | functions before wasm-opt | file | functions | data segments |
|---|---|---|---|---|---|
| ABI 8 (develop, 63239cd) | 5,480,465 B | not kept | 3,390,994 B | 3,977 | 1,475,359 B |
| icons from the host only | 4,241,364 B | 8,379 | 2,147,428 B | 3,985 | 250,706 B |
| both (ABI 9) | 3,917,985 B | 7,715 | 2,059,928 B | 3,831 | 250,113 B |

- **The icon table was 1.22 MB of each viewer's data**, and the file falls by the same. It
  costs no functions: the table is data, and the code that reads it is one lookup.
- **External tagging cut 664 functions before wasm-opt (7.9%)** and 154 after it (3.9%),
  and 87 KB of the file. "Smaller plugins" measured 534 before wasm-opt on the ABI 8 build;
  this branch measures it with `ErrorWire` untagged too. wasm-opt had already merged much of
  the buffering code, so the cut after it is about half what it is before.

## Before and after

`compile_cost` as in "Smaller plugins", three runs each, before and after in turn, on a
machine whose load average was 15 to 25 from other work. "Before" is develop at 63239cd, the
viewers built by `scripts/plugins/build.sh` there. The example prints MB as MiB.

| viewer | file | functions | serial compile | serial peak over start | parallel peak over start | compiled copy |
|---|---|---|---|---|---|---|
| kanban, ABI 8 | 3.39 MB | 3,977 | 1.60 to 1.87 s | 66.3 to 66.5 MB | 133 to 137 MB | 7.74 MB |
| kanban, ABI 9 | 2.06 MB | 3,831 | 1.55 to 1.81 s | 62.4 to 63.1 MB | 129 to 134 MB | 6.37 MB |
| timeline, ABI 8 | 3.61 MB | 4,237 | 1.72 to 1.99 s | 71.9 to 72.3 MB | 146 to 151 MB | 8.36 MB |
| timeline, ABI 9 | 2.28 MB | 4,089 | 1.86 to 2.06 s | 67.5 to 68.0 MB | 136 to 150 MB | 6.98 MB |
| todo, ABI 8 | 3.29 MB | 3,789 | 1.46 to 1.87 s | 63.7 to 64.1 MB | 128 to 133 MB | 7.41 MB |
| todo, ABI 9 | 1.96 MB | 3,643 | 1.39 to 1.51 s | 59.0 to 61.0 MB | 125 to 142 MB | 6.03 MB |

The two plugins that do not ship: `hello-viewer` 1,735,154 → 1,646,040 bytes (3,163 → 3,017
functions), `stuck-viewer` 1,110,552 → 1,015,381 bytes (1,656 → 1,550).

- **Each viewer is 1.33 MB (37 to 40%) smaller**, and its compiled copy, which the app maps
  at every start, 1.4 MB smaller.
- **Compiling costs about the same.** The functions fell by 3.5 to 3.9%, and the compile's time and
  peak follow the functions (about 4 MB less at the serial peak). Time differences are
  within this machine's noise.

## Running

`tests/viewer_runtime.rs` (`--ignored`, one thread), with each side's compiled copies already
cached, so "first render" is loading the cached copy, instantiating and the first draw.
Four rounds, ABI 8 and ABI 9 in turn, on a machine whose load average was 50 to 58 from
other sessions' builds: the best round of each, which the load disturbed least, and the
range of the click medians.

| viewer | first render, ABI 8 | first render, ABI 9 | click median, ABI 8 | click median, ABI 9 |
|---|---|---|---|---|
| kanban, 300 cards | 63.6 ms | 56.2 ms | 2.09 to 3.27 ms | 2.26 to 2.69 ms |
| timeline, 300 items | 50.2 ms | 45.6 ms | 2.37 to 3.34 ms | 1.85 to 2.61 ms |
| todo, 246 items | 167.1 ms | 126.4 ms | 2.17 to 11.13 ms | 1.76 to 2.56 ms |

- **Running is no slower.** An icon now crosses into the host once per name (the guest keeps
  what the host answered), and a click costs the same. The first render is a little faster,
  most for the todo list; with this much load that is a direction, not a number to quote.
