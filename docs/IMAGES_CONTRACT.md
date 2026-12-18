# Images contract: pictures in a node's text, stored once beside the store

Status: written by the PM, 2026-10-01, from Joe's choice of that day (a blob store per
store, over images inline in the document or links only). Wave 1's server side is built
on branch `images` (2026-10-06, not merged): see "Built in wave 1 (server side)" at the
end. The app's loader and inserting are built on branch `pictures-ui` (2026-10-07, not
merged), for the desktop and for plain stores in the browser: see "Built in wave 1 (app
side)". Waves 2 and 3 are built (2026-11-13, see "Built in wave 2" and "Built in wave
3"): pictures replicate to every replica and every share member whose documents name
them, plain and encrypted, hosted and relayed. Waves 4 and 5 are built too (2026-11-13,
"Built in wave 4", "Built in wave 5"): the browser puts and shows pictures in encrypted
stores, and an import brings its pictures in as canvases.

## The decisions (Joe, 2026-10-01)

1. **A blob store per store**, over images inline in the document or links only.
2. **20 MiB per image.** A larger image the person pastes, drops or picks is **scaled down
   to fit, with a notification**, never refused (see "Too large").
3. **Eager fetch:** every replica holds every picture its documents name, for offline use.
4. **No deleting:** a blob is never deleted while its store exists, because undo, history
   and "Put Back" can bring a reference back.

## The shape

An image is rinch's `image` node (an inline atom, already in the collaboration scope at
rinch `301cbbb`) in a node's text, with `src` a Pimble blob URL:

```
pimble-blob:<store uuid>/<blob id>
```

The bytes live once, beside the store, as an **immutable blob**. The reference in the text
is co-edited like every other character: inserted, moved, deleted, undone and merged by the
one write path (`applyEdit`). The blob itself is never edited, so there is nothing to merge
and nothing to keep in step; it only has to be present wherever a document that names it
is. That is the whole design, and it keeps the rule that everything a person edits is
co-editable.

- **A blob id is random** (128 bits, base32), not a hash of the bytes. In an encrypted
  store the hosted server sees ids; a hash of the plaintext would let it confirm that a
  store holds a known picture. Integrity comes from the blob's own header (below) and, in
  a vault, from the AEAD. Pasting the same picture twice stores it twice; that is accepted.
- **Images only:** PNG, JPEG, GIF, WebP, AVIF. Never SVG (it can carry script; rinch's own
  HTML path already refuses `data:image/svg+xml`). Limit 20 MiB per image (decision 2).
- The store uuid in the URL is the canonical store, as in `pimble:` links, so an image
  shown through a mount or copied into another store's text still names where it lives.
  Copying a node between stores (`transplantNode`) copies the blobs its text names into the
  destination and rewrites the URLs in the transplanted copy's text, in the same edit.

## On disk (a plain store, a replica)

`<store>/blobs/<blob id>`: a header (magic `PIMG`, version, MIME type, byte length,
SHA-256 of the image) followed by the image bytes. Written to a temp name and renamed, so a
blob is either whole or absent. Every read checks the header and the file's length; the
hash is checked by every read of a whole blob and once per chunked fetch (the read at
offset 0, "Ranged reads" below). A mismatch is an absent blob plus a log line.

What a node references is derived from its content, like its links:
`NodeDoc::blob_refs() -> Vec<BlobRef>` (and `blob_refs_of(bytes)`), reading every `image`
atom in the `content` root.

## RPCs

| RPC | What |
| --- | --- |
| `putBlob { store_id, node_id, mime, bytes }` → `{ url }` | store a new blob for an image about to be inserted in `node_id` (authorized as a write of that node; `node_id` is what scoped grants judge) |
| `getBlob { store_id, blob_id }` → `{ mime, bytes }` | read one (authorized as a read of any node that may reach it; below) |
| `haveBlobs { store_id, ids }` → `{ missing }` | which of these this server lacks |

`putBlob`/`getBlob` take and return `offset`/`total`, and a blob is assembled
server-side before it is renamed into place. A current client sends the bytes as binary
frames on its connection ("The binary blob path", below); the JSON methods, with `bytes`
base64, are answered for clients and servers from before it.

## The binary blob path (designed 2026-12-07)

Why: base64 inside JSON-RPC cost a third more bytes, an encode and a decode on each side,
and a JSON string the size of the chunk, even between the desktop app and its own server.
The server read the whole blob (up to 20 MiB) and hashed it for every 3 MiB chunk it
served. On the 1,000-note SyntheticRich store (309 pictures) that queued 1.8 GB of base64
in the server's writer before PR #10 (docs/EFFICIENCY_STUDY.md, "binary blob path").

- **Frames, not a second endpoint.** Every connection carries `Frame::Text` (JSON-RPC, as
  before) and `Frame::Binary` (a blob frame). The three transports are thin adapters onto
  the one session (`pimble_rpc::dispatch::session`): the desktop's WebSocket (binary
  WebSocket messages), the in-process channel (a `Vec<u8>`), and the browser's
  `MessagePort` (an `ArrayBuffer`, transferred, not copied). Nothing new is reachable and
  nothing about auth changes: a frame arrives on a connection the HTTP edge already
  admitted, carries that connection's principal, and is judged exactly as `getBlob` /
  `putBlob` are (`blobs_for_read`, `blob_target_for_write`).
- **The native WebSocket is served by the session.** The server's HTTP-edge layer stack
  (auth first) ends in one (`pimble-server/src/ws_session.rs`) that takes the WebSocket
  upgrades offering `pimble.frames.1` and runs the session over them
  (`tokio-tungstenite`); every other request, plain HTTP POST and an older client's
  WebSocket included, goes on to jsonrpsee unchanged. Those sockets are limited to 100 at
  once (jsonrpsee's own limit on connections, which stops counting one once its upgrade
  is handed over), and end when the server stops or hands over, as jsonrpsee's do. The client's WebSocket is
  `tokio-tungstenite` natively and the browser's `WebSocket` in wasm, both demultiplexed
  by one shared module in `pimble-client`: text to jsonrpsee's client, binary to the blob
  calls waiting on it.
- **Negotiated.** A client offers the WebSocket subprotocol `pimble.frames.1`; a server
  that serves frames accepts it. A server from before (or anything between, such as the
  relay, which carries only text) does not, and the client then connects again without
  it and uses the JSON methods on that connection. The in-process channel always carries
  frames (both ends are one build). A local server is never older than its clients
  (`local.rs` hands an older one over), so between the app, the MCP, the CLI and their
  server the JSON methods are never used.
- **Asked where nothing negotiates.** A browser page's `MessagePort` reaches the worker of
  the leader tab, which may be another version: a tab loaded before a deploy keeps
  leading, and a newer page's blob frame would reach a worker that skips anything but
  text, leaving the call unanswered. So a client over a port (and any client made with
  `PimbleClient::over_bridge`) asks before its first picture with the JSON-RPC call
  `pimble_blobFrames` (`BLOB_FRAMES_METHOD`). The session answers it itself with the
  frames' version, `1` (`BLOB_FRAMES_VERSION`, the `1` of `pimble.frames.1`); it is not
  an API method, so jsonrpsee never answers it. An older worker answers "method not
  found", and the connection keeps to the JSON methods; only a failed connection leaves
  the question open for the next picture. One round trip, once per connection, and no
  wait on a timeout: the answer is definite either way. An older page never asks and
  never sends a frame, so a newer worker serves it as before. `web/hub.js` hands frames
  on without looking at them, so tabs of any versions relay each other's connections.
- **A blob frame** is the payload first, then a small JSON header, then the header's
  length (`u32` LE) and the magic `PBF1`, so decoding truncates the frame to the payload
  and copies nothing. Requests: `get { id, store_id, blob_id, offset }` and `put { id,
  store_id, node_id, mime, offset, total, blob_id?, copy_of? }` with the chunk as payload.
  Answers name the request's `id`: `read { mime, offset, total }` with the bytes,
  `stored { url, received, complete }`, or `error { code, message }`, the same codes and
  sentences the JSON methods answer.
- **Chunks of 1 MiB** (`BINARY_BLOB_CHUNK_BYTES`), so a 20 MiB picture never holds the
  connection for longer than one of them while edits wait behind it. The client knows
  the length from the first answer and assembles into one buffer of that size.
- **Ranged reads.** `BlobStore::read_chunk` reads the header and only the bytes asked
  for. The hash is checked once per fetch: the read at offset 0 hashes the file in 1 MiB
  pieces before answering (never holding it whole), and a file that fails is an absent
  blob, as before. A later chunk reads only its range and checks only the header and the
  file's length, since hashing again would hash a 20 MiB picture once per chunk; its
  bytes are the ones that hashed, because a fetch starts at offset 0 and continues where
  the last chunk stopped, and a named blob's file never changes. A caller that starts
  past 0 gets bytes checked for their length alone.
- **The limit on a message.** A WebSocket connection is held to `MAX_MESSAGE_BYTES` a
  JSON-RPC message by the session (`pimble_rpc::message_limit`), as jsonrpsee held it: a
  request over it is answered "Request is too big" (`-32007`) and an answer over it is
  replaced with "Response is too big" (`-32008`), each naming the call's own id, so the
  call fails and the connection stays (docs/DRAWING_CONTRACT.md "Large canvases"). The
  client refuses to send a request over it with the same answer, and the socket itself
  reads up to 64 MiB more, so a message just over the limit reaches the session to be
  answered. A notification over it ends its subscription with `-32008`. Each connection
  has at most 256 calls and blob frames in flight; past that the session stops reading
  it until one is answered. A blob frame whose header names no request is answered with
  "Invalid request" and a null id, never left waiting. The in-process channel and a
  worker's port have no limit on a message, as before the session.
- **The JSON methods stay.** `getBlob`/`putBlob` keep their shape and are answered
  through the same ranged read, so older clients notice nothing; a current client uses
  them only towards a peer that does not read frames (an older server or worker, the
  relay). No minimum client version is enforced, so older desktops, CLIs and pages still
  call them, and older servers and workers know nothing else. Retiring them, and the
  client's fallback, is a later decision (Joe's), to be taken with a way to refuse
  clients too old to follow.

## Who may read a blob

A blob is readable by whoever may read a node whose text names it. On a plain store the
server knows this (it reads the documents: `Reach` in `handler.rs` judges a blob by the
nodes that reference it, through an index `blob id -> referencing nodes` kept beside the
search index and rebuilt with it). A blob still named only by a tombstone stays readable
to whoever may read that tombstone, so "Put Back" brings its pictures back.

## Replication

- **Sync link (plain replica):** after each reconcile and each live update the link
  collects the blob refs of the documents it applied, asks `haveBlobs` of whichever side
  lacks them and copies them across with `getBlob`/`putBlob`. A missing blob never blocks
  a document: the text arrives first, the picture when its bytes do.
- **Eager:** a replica fetches every blob its documents name, so it works offline
  (decision 3).
- **Encrypted stores (vault link, relay, shares):** a blob is a vault document of its own,
  `blob:<blob id>`, with one entry (or several for an image over the 3 MiB catch-up size,
  each a chunk), encrypted in the `PB` layout under **its own data key** with associated
  data `"{store_id}/blob:{blob id}"`. Its data key is wrapped under every scope key that
  may read it, exactly as a document's is (`WrappedDek`, `vaultSetDocKeys`): the owner's
  share upkeep (`share.rs`) wraps a blob's key for a share when a node in that share names
  it, and adds the blob to the share's published scope set, the same as it does for a
  document entering a share; a member who inserts an image in a share uploads it with the
  share key's wrap on its first `vaultAppend`, and the server extends the scope set as it
  does for a new document naming a parent the member may write. The hosted server sees an
  id and ciphertext, nothing else.
- **The browser** fetches and decrypts a blob through the vault client when an image needs
  it and hands the editor an object URL (`blob:`); keys stay in memory as today.

Nothing about images changes where data goes: a blob is uploaded only to where the
store's documents already go (its hosted twin, its relay, a linked server). An unhosted
store's images stay on the machine.

## Showing and inserting images

- **Desktop:** an `ImageLoader` the app installs resolves `pimble-blob:` URLs by `getBlob`
  on the local server, and passes everything else to rinch's default loader.
  (`http:`/`https:` images keep loading as rinch loads them.) A missing blob shows a
  placeholder with "This picture has not arrived yet." and loads when it does.
- **At the size shown** (2026-12-09): a picture in text is a canvas, and its loader hands
  rinch the picture made at the width it is shown at, never its original bytes when
  those are wider (`pimble_image::preview`, decoded from the header's size at the
  coarsest power of two still as wide as shown: a JPEG scaled in its DCT, a PNG a row
  at a time, never the full size first), and a `pimble-blob:` picture with no canvas
  (put in before every picture was one) is answered the same way, by the same loader
  (`text_boards`); boards hold each picture decoded at the
  detail they draw it at. docs/IMAGE_MARKUP_CONTRACT.md, "Pictures held at the size
  drawn".
  When the loader lets go of pictures no open text shows (the sweep 500 ms after a pane
  opens or closes a note, or 1.5 s after an edit), it calls
  `rinch::image::release_unused_images`, so rinch drops their decoded pixels then rather
  than keeping up to its 16 MiB budget of them (2026-12-09).
- **Inserting:** paste an image, drop an image file, or Edit > "Insert Image..." (a file
  dialog). Each one calls `putBlob` and then `EditorHandle::insert_image(url, alt)`; the
  insert is an ordinary local edit and travels like typing.
- **Web:** the same three ways, `putBlob`'s vault equivalent through the vault client, and
  an object URL for display.
- **Too large** (decision 2): before `putBlob`, an image over 20 MiB is scaled down, in
  the client that is inserting it (desktop, web, MCP alike: one function,
  `pimble_core::image_fit` or a small crate of its own, on the `image` crate, native and
  wasm). It keeps its aspect ratio and is scaled by `sqrt(limit / size)`, then by 0.9 per
  step until the encoding fits. It is re-encoded as PNG when it has transparency, else as
  JPEG at quality 90 (WebP and AVIF become one of those two; nothing else in the stack can
  write them). EXIF orientation is applied first and the rest of the metadata is dropped.
  The insert then goes ahead, and the person is told in one sentence: "This picture was
  34.2 MiB, so it was scaled to 4032 × 3024 (18.6 MiB) to fit Pimble's 20 MiB limit." (a
  notification on the desktop and in the browser; the MCP tool's answer says the same).
  An animated GIF over the limit cannot be scaled frame by frame here: its first frame is
  kept as a still, and the sentence says so. The server enforces the limit regardless and
  refuses an oversize `putBlob` with "Pictures can be at most 20 MiB."
- **Search** indexes an image's `alt` text as part of the block it sits in.
- **Markdown** (docs/MCP_CONTRACT.md): `![alt](pimble-blob:...)` both ways; the MCP's
  `attach_image` tool (a local file path in, a blob and an inserted image out) comes in
  the MCP's own waves.

### When a picture is not added (2026-12-17)

Before this a failure was a notice in the status bar for 8 seconds, with nothing in the
log, and several failures said nothing at all. Now every way to add a picture (a paste, a
drop, the Insert menu, the toolbar, a row's "Canvas from Picture...", a canvas's own
picture button) says it in one place, `pictures::not_added` (`pictures/failures.rs`):

- **A strip at the top of the pane** the person is looking at: "The picture was not added."
  (or "3 pictures were not added.") and why, each reason once. It stays until dismissed,
  until pictures are added there again, or until the pane closes. A picture for the tree is
  said in the focused pane; one whose pane closed meanwhile, too.
- **The reason is in plain words.** The system's own ("Access is denied. (os error 5)")
  become ours by the error's kind: not allowed, no room, a disk that takes no changes, a
  file in use, else "system error N".
- **One warning in the log** per failure, with the error's kind and number and never a
  file name, a path or a title.
- **Nothing waits for ever.** `pictures::put` is the one way a picture being added is sent:
  a command that cannot be sent fails at once, and one nobody answers within three minutes
  fails then. An answer after that finds nothing waiting; the stored blob is unreferenced.
- **A picture's canvas node that could not be made** is said as the picture's failure
  (`Asked::CreateNode`).
- **Files dropped on a note's text that its editor leaves alone** (no picture, a locked
  note, an AVIF, one over rinch's 64 MiB) come to `pictures::add_dropped_files`, which puts
  the pictures in at the caret and says the rest (judging each by its first bytes, so a
  large file that is no picture is never read whole). Desktop only: in the browser such a
  file is still ignored without a word.

Still silent, inside rinch: a file it took and then could not read, and a paste or drop
whose document was replaced before its bytes were read.

## rinch: what must go upstream (pull requests on joeleaver/rinch)

1. **An app-installed image loader.** Today `App` hard-wires `NetworkImageLoader` (with
   `image-network`) or `FileImageLoader`. Add `App::image_loader(Arc<dyn ImageLoader>)`
   (or a scheme-keyed resolver that falls back to the default), on the desktop.
2. **The same on the web:** a resolver `src -> Option<String>` that `rinch-web` consults
   before handing an `<img>` its `src`, so `pimble-blob:` can become an object URL.
3. **Image paste and drop in the editor:** an `EditorHandle` hook,
   `on_image_input(|ImageInput { bytes, mime, name }| -> Option<(src, alt)>)`, called when
   the clipboard holds an image or an image file is dropped, with the insert made by the
   handle when the app answers. Without the hook, paste of an image does nothing (never a
   `data:` URL in a collaborating document: that is the inline option Joe did not choose).
4. **Collab check:** confirm an `image` atom's `src`, `alt`, `title` attrs round-trip and
   merge (they are in scope at `301cbbb`; a test that changes `alt` on two peers
   concurrently).

## Pimble side

- `pimble_crdt::Block`: `Run` gains an inline image (`Inline::Image { src, alt, title }`)
  alongside text, plus `HardBreak`, and `Block::HorizontalRule`, so `blocks()` and
  `from_blocks` cover what rinch's collaboration scope now covers (done; block quotes
  and tables joined with v0.6.0).
- `NodeDoc::blob_refs`, the blob store in `pimble-store`, the three RPCs, `Reach` for blobs,
  the sync link and vault link carrying them, share upkeep wrapping their keys.
- The app's loader, the paste/drop/menu insert, the placeholder.
- The web's vault-client fetch and object URLs.
- The Scrivener importer brings a document's pictures in as blobs.

## Waves

1. rinch PRs 1, 3 and 4; the `Block` additions; `blob_refs`; the blob store and the three
   RPCs; the desktop loader and inserting. Verified on one machine: paste a screenshot,
   reopen the store, it is there.
2. Plain replicas: the sync link carries blobs; `Reach` for blobs; transplant copies them.
   Verified with two servers and a cut link.
3. Encrypted: blobs as vault documents, data keys and wraps, share upkeep, members
   inserting images in a share, the relay. Verified on the local stack: only ciphertext on
   the hosted disk, a member sees the owner's picture with the owner offline.
4. Web: rinch PR 2, the vault client's fetch, paste and drop in the browser.
5. Importer pictures; the MCP's `attach_image`.

## Built in wave 1 (server side)

Storage and RPCs for a plain store or replica; nothing in the app, the sync link, vault
stores or the web yet.

- **`pimble-core`** (`blob.rs`): `BlobUrl` (`pimble-blob:<store uuid>/<blob id>`, one
  parser, one printer), `BlobId` (128 random bits as 26 characters of lowercase base32,
  parsed strictly: it is a file name), `ImageMime` (the five accepted types, `parse` and a
  magic-number `sniff`), `MAX_IMAGE_BYTES`, and the two refusal sentences.
- **`pimble-crdt`**: `NodeDoc::blob_refs` / `blob_refs_of` (`BlobRef { url, alt, path }`
  for every `image` whose `src` is a blob URL, in document order, at any depth), read
  from the projected model as links are. `Block` gained `HorizontalRule`, and a
  paragraph's or heading's content is `Vec<Inline>`: `Text(Run)`, `Image(Image { src,
  alt, title, marks })`, `HardBreak`.
- **`pimble-store`** (`blobs.rs`): `BlobStore`, reached as `LocalStore::blobs()` and
  `StoreManager::blobs(store)`. `<store>/blobs/<blob id>` is `PIMG`, a version byte (1),
  the MIME type (a length byte and the bytes), the image's length (`u64` LE), its
  SHA-256, then the image. Written as `.<blob id>.part` and renamed; every read checks
  length and hash. `put`, `put_as` (a given id: the same bytes are a no-op, other bytes
  an error), `get`, `has`, `missing`, `upload_chunk`, and `sweep_partial` (run when the
  store opens; a new upload also clears parts an hour old).
- **RPCs**: as the table above, with chunking spelled out. `putBlob { store_id, node_id,
  mime, bytes, offset?, total?, blob_id? }` answers `{ url, received, complete }`: a
  picture that fits one message is sent whole; otherwise the first request carries
  `total`, the answer's `url` names the id, and each later chunk names that `blob_id` and
  the `offset` it continues from, in order. `getBlob { store_id, blob_id, offset? }`
  answers `{ mime, bytes, offset, total }`, at most one chunk at a time. A chunk is 3 MiB
  (`BLOB_CHUNK_BYTES`; 4 MiB as base64): the message limit in force is jsonrpsee's
  default of **10 MiB**, not 16, since neither the server nor the client sets one.
  `PimbleClient::put_blob` / `get_blob` / `have_blobs` hide the chunks.
- **Who may**: `putBlob` is judged as `applyEdit` on `node_id` is (role, a member's
  scope, a read-only replica); for a mount node the picture goes to the mount's source
  store, judged there, and the URL names that store. `getBlob` / `haveBlobs` were for the
  operator and whole-store readers, a share's member refused, until wave 2 (below). A
  vault store answers `-32005`.
- **CLI**: `put-blob <store> <node> <file>` (prints the URL; the type comes from the
  file's first bytes) and `get-blob <url> <out file>`.

## Built in wave 1 (app side)

Built on branch `pictures-ui` (2026-10-07, not merged), on the storage half above and
rinch's `pimble/images` branch. One module, `crates/pimble-app/src/pictures.rs`, serves the
desktop and the browser; only the file picker differs between them.

- **Protocol** (`protocol/`, `commands/api.rs`): `BackendCommand::PutBlob { store_id, node_id,
  bytes, request_id }` answers `BlobStored { request_id, result }` with the `BlobUrl` and
  the notice sentence, or a refusal sentence; `GetBlob { url }` answers `BlobLoaded`. Both
  run as tasks beside the command loop, so typing does not wait behind a picture, and on
  the desktop `pimble_image::fit` runs on a blocking thread. In the browser the page waits
  while an oversize picture is scaled (one thread).
- **Inserting**: a pasted picture and a dropped image file reach the app through
  `EditorHandle::on_image_input`, registered on each pane's editor; Edit > "Insert
  Image..." is rinch's file dialog on the desktop and a hidden `<input type="file">` in
  the browser. All three call `add_picture`, which keeps the anchored place, sends
  `PutBlob`, and inserts with `insert_image_at` when the URL comes back (at the caret when
  a peer's change re-projected the document meanwhile and the anchor is gone). `alt` is the
  file's name without its extension, empty for a pasted bitmap. A note this device may
  only read, or a pane with no note, answers with a sentence and sends nothing. The notice
  and every refusal go to the status bar's notice line.
- **Showing**: one loader for the `pimble-blob:` scheme (`rinch::image::register_image_scheme`,
  which rinch-web honours too by making the object URL itself, so there is no
  browser-only resolver). It is the loader of pictures in text (`text_boards`), and it
  never hands rinch a picture's stored bytes (2026-12-09: rinch decoded and kept every
  photo at full size): it answers one transparent pixel until the picture is here, then
  the picture as a canvas in text shows it, a preview no wider than the text or drawn
  with its board, and `rinch::image::reload_image` when that is made. It never blocks: a
  picture not held is asked for with `GetBlob` once. Fetched bytes sit in a cache keyed by `BlobUrl`, 64 MiB,
  least recently used out first. That cache (`pictures/showing.rs`) is the one way a
  picture's bytes are fetched: a picture in text and a board's decoding both ask it (`pictures::want`), so a picture is fetched once
  however many ask, and asked again only when its `GetBlob` could not be sent or has been
  on its way a minute. That asking again is the retry timer's (below), never left to a
  look: while any ask is outstanding the timer runs, and each pass sends again every
  `GetBlob` that never left (the command queue was long) or whose answer has not come in a
  minute (a picture behind a long event queue is dropped rather than held with every
  other picture's bytes: `protocol/channels.rs`, the one place that says what either queue
  may drop); the answer reaches every waiter, so a picture comes with nobody
  looking again. A picture that just arrived is kept out of eviction until those who
  waited on it have read it (a canvas drawn again), or a minute at most,
  and a read through `pictures::held_bytes` counts as a use. A canvas in text waiting on a picture is drawn again when that
  picture arrives, not when any does, and what canvases in text keep is let go of when no
  open note shows them (2026-12-07: before, each arrival drew every canvas ever shown
  again, each asking anew for its evicted picture, and the app grew past 9 GB). A picture that is not here is asked for again when a document opens
  and when the connection comes back, and, while any is missing or asked, on a timer (2 s, doubling
  to once a minute, back to 2 s when one arrives; `pictures::ask_again_later` arms the pass,
  canvases' too through `boards::retry_missing_pictures`), so an open note or canvas shows a picture
  a moment after the copier brings it (2026-11-13). Pictures are never wider than their pane.
- **Pasted HTML** (`PicturesPlugin::handle_paste`): every `<img>` whose `src` is not a
  `pimble-blob:` URL of a store open here is left out, with a sentence; a top-level block
  that held only such pictures goes with them. No `data:` or remote address enters a
  document. Remote pictures are not fetched into blobs.
- **Encrypted stores**: in the browser a vault store (open or only known from the
  account's list) answers `PutBlob` with "Pictures in encrypted stores are not available
  in the browser yet." and writes nothing, and its pictures are not fetched. On the
  desktop a hosted store's replica is a plain local store, so pictures are added and shown
  there, but **they do not travel**: neither the sync link nor the vault link carries
  blobs yet (waves 2 and 3), so another device sees the image's place and no picture.
- **CLI**: `blob-refs <store> <node>` prints the pictures a node's text names.
- **Verified** (2026-10-07): on the desktop, in an isolated app driven over the debug
  port, "Insert Image..." with a PNG (the blob read back byte for byte with `get-blob`),
  the paste and drop hooks through `PIMBLE_DEBUG_PICTURE_AS` (a real clipboard paste and
  a real OS drop were not exercised), the same note in two panes, an edit from the CLI
  beside it, a restart, a 24.3 MiB PNG scaled with its notice, an SVG and a text file
  refused, and a read-only store refused. In Chromium on the local stack, in a plain
  hosted store: a synthetic paste event and the file input (handed its file by script, the
  browser's own chooser not opened) stored, inserted and showed pictures, and they were
  still there after a reload; in an encrypted store the refusal sentence and nothing
  inserted. Firefox was not run.
- **Not built, against the text above**: the placeholder that says "This picture has not
  arrived yet." (a missing picture shows whatever rinch shows for an image that failed to
  load); a share's member on a plain hosted store is still refused `getBlob` by the
  server, so sees no pictures (wave 2 lifted that). A missing picture was shown only when
  its note was next opened until the retry timer (2026-11-13, "Showing"). A picture stored
  for a note that was closed before the upload finished stays in the blob store,
  unreferenced. `PIMBLE_DEBUG_PICTURE` (and `PIMBLE_DEBUG_PICTURE_AS=paste|drop`) names a
  file that "Insert Image..." takes instead of opening the dialog, for driving the
  desktop app over rinch's debug port; it is read only when set.

## Built in wave 2 (plain replicas)

Built 2026-11-13. Tests: `crates/pimble-server/tests/pictures.rs` (two servers: live both
ways, a 7 MiB picture in chunks, a cut link, a picture named before its bytes exist, a
transplant) and `tests/blobs.rs` (who reads what).

- **What a document names** is `NodeDoc::pictures()`: the image atoms of its text
  (`blob_refs`) and every `pimble-blob:` string under its `data` root, a fragment allowed,
  which is how a canvas element's picture counts (`data.board`, `data["board:<id>"]`) and
  how any plugin's would. `crate::pictures::PictureRefs` in the server caches each
  document's pictures by its state vector, so asking again about an unchanged document
  costs a state vector, not a projection. **Deviation:** the contract's index `blob id ->
  referencing nodes` "kept beside the search index" is this in-memory cache, filled on
  demand; nothing is stored.
- **The copier** (`crate::pictures::spawn_copier`), one per link connection, beside the
  presence link: after the reconcile it looks at every document; afterwards, 400 ms after
  any document of the store changes here (an edit here, or one the link merged in), at
  those. A look asks `haveBlobs` of the remote and the local blob store which side lacks
  each picture named, and copies it with `getBlob` and `putBlob { copy_of }`, either way.
  A picture neither side holds yet (its uploader is still sending it) is looked for again
  at 2 s, doubling to a minute. The text is never held up by its pictures.
- **`putBlob { copy_of }`** keeps the id a blob was minted with (`BlobStore::put_as`, and
  `upload_chunk_as` for one in chunks); one already held is answered complete at once. A
  copy through a mount is refused (the id would name the wrong store).
- **Who may read**: `getBlob`/`haveBlobs` for a share's member are judged by the
  documents in the member's reach that name the blob (`RpcHandler::readable_pictures`),
  tombstones included. A blob no readable document names is refused as "no grant for this
  document"; `haveBlobs` never reports one missing. `BLOBS_IN_SHARES_REFUSAL` is gone from
  the server.
- **Transplant**: every blob of the source store a planted document names is copied into
  the destination under its id, and the planted copy is renamed to it
  (`NodeDoc::move_pictures`, text atoms and `data` strings) in the same broadcast edit. A
  picture the source does not hold keeps its old name.
- A read-only replica fetches and never sends.

## Built in wave 3 (encrypted: vault link, shares, relay)

Built 2026-11-13. Tests: `crates/pimble-server/tests/share_pictures.rs` (only ciphertext
on the hosted disk; a 5 MiB picture in chunks; a member gets the owner's picture, a second
member sees a member's picture with every owner device off, and it reaches the owner when
it is back; a picture outside the share reaches no member; one put in a node already
shared reaches a reader) and `tests/relay.rs` `pictures_go_both_ways_through_the_relay...`.

- **A picture is a vault document**, `VaultDocId::Blob(id)`, named `blob-<id>` on disk
  and in its associated data (**deviation:** a dash, not the contract's colon, because the
  name is a directory and a relay's twin can be on Windows). Its entries are
  `pimble_rpc::vault::PictureChunk`s (`PBLC`, version, MIME type, total length, offset,
  bytes), at most 2 MiB of picture each, encrypted in the `PB` layout under the picture's
  own data key; `open_picture` assembles them in order and takes only a run that starts at
  0 and continues where the last stopped, so a stray entry is passed over. The first
  append carries the key's wraps (`new_picture_key`: every scope key covering a node that
  names it, as `seal_plan` chooses for a new document) and names that node as `parent_id`.
- **Never seen by a client from before**: blob documents are listed only to a
  `vaultListDocs { blobs: true }` and their appends are never announced (`VaultAppended`
  is not sent), so an older desktop or web app never meets the new variant. Readers
  fetch a picture when a document names it (the copier, `VaultRemote`), and look again on
  the copier's backoff while it is absent or not yet readable.
- **Hosted server**: a scoped member reads a blob document in its scope's picture set
  (`scopes.json` `blobs`, per root, which only grows until the scope is removed); a
  member's first append of a new one, naming a node they may write, adds it to every scope
  of theirs holding that node (`vault_extend_scope_blobs`). Owners publish with the new
  `addScopeBlobs { store_id, root, blob_ids }`.
- **Share upkeep** (`Upkeep::pictures` in `share.rs`): for each share, the pictures its
  documents name get their data key wrapped under the share key (and the store key, for a
  member's), then join the share's scope, wraps first. It runs with every pass; a pass is
  now also due a second after a text or data change (a picture put in a shared node), and
  at once after a copier sends a picture (`ShareCommand::PassNow`). What a connection has
  wrapped and published is remembered, so a quiet pass is in memory.
- **A send cut short is finished** (2026-11-13, after the first cut): a picture whose
  document on the twin has fewer entries than the picture takes
  (`picture_chunk_count`) counts as missing there for any device that holds it whole, and
  that device's send reads the document (`picture_progress`) and appends what it lacks
  under the key it was begun with (`continue_picture`): from where its run stopped, or
  every chunk again when the run cannot be continued, which a reader takes as a fresh
  start (a first chunk restarts the run). Test: `share_pictures.rs`
  `a_picture_whose_upload_stopped_half_way_is_finished_by_its_sender`.
- **The relay** needed nothing of its own: its face is the same server, its twin the same
  vault store, the link the same vault link.
- The app is unchanged: a fetched picture lands in the local blob store, and the app shows
  it the next time it asks: opening the note, reconnecting, or the retry timer an open
  note or canvas runs while a picture is missing ("Showing"). Nothing announces it.

**Verified on the local stack** (2026-11-13, `scripts/local-stack/README.md`, "The
pictures walk-through"): an owner's picture on a canvas in a shared folder reached both
members byte for byte, one in an unshared note reached neither; a member's picture
reached the other member with every owner device off and the owner when it came back;
the hosted disk held no run of any picture's bytes; and in a member's desktop app both
canvases opened with their pictures drawn.

## Built in wave 4 (the browser, encrypted stores)

Built 2026-11-13. Plain stores in the browser had pictures since wave 1; an encrypted
one now does too.

- `VaultClient::put_picture` (`web/src/vault.rs`) makes a picture's vault document the way
  the desktop's vault link does (`pimble_rpc::vault::new_picture_key`, `picture_chunks`,
  `seal_picture`: a fresh data key wrapped under every scope key the page holds that
  covers the node, the first entry naming the node), and keeps the bytes for the page's
  life, so the picture shows at once. `get_picture` answers from that copy or fetches the
  document and opens it (`open_picture`); a picture not there whole, or not readable yet,
  is "This picture has not arrived yet.", which the app's loader asks again about when the
  note opens and when the connection comes back.
- `VaultBackend::put_blob`/`get_blob` call them; `CAPABILITIES.pictures` is true. The
  refusal sentence "Pictures in encrypted stores are not available in the browser yet."
  is gone. Paste, drop and Edit > "Insert Image..." are the app's own, unchanged
  (`crate::pictures`), and rinch PR 2 was not needed: one `pimble-blob:` scheme loader
  serves both targets since wave 1.
- Share upkeep stays the owner's desktop's: a picture a member or the owner puts in the
  browser is wrapped under the keys the page holds, and an owner's device adds the rest.
- Test: `web/src/vault_backend/tests.rs`
  `a_picture_goes_out_encrypted_and_comes_back_from_the_twin`.
- **Verified on the local stack** (2026-11-13), as a share's editor in Chromium: the
  owner's canvas drew its picture; three pictures put in a note with "Insert Canvas from
  Picture..." reached the twin as `blob-<id>` documents and the owner's machine byte for
  byte; each drew in the note at once and again after a reload.
- **Found by that walk-through, and fixed**: a canvas in text whose picture was not held
  when it was first drawn stayed a one-pixel placeholder until something else edited the
  note (in every kind of store, desktop and browser): it asks for the bytes itself
  (`text_boards::held_picture`), and `boards::blob_loaded` tells only the canvas view.
  `BlobLoaded` now also tells the text's canvases (`text_boards::picture_arrived`).

## Built in wave 5 (import; the MCP)

Built 2026-11-13.

- **Import** (`pimble-import`): an import's pictures are `Imported::pictures` (`Picture {
  mime, bytes }`), each named in the blocks by an image whose `src` is
  `pimble-import:<index>`. RTF (and so Scrivener's `content.rtf`): `\pict` groups with
  `\pngblip` or `\jpegblip` data, inside `{\*\shppict}` or alone; `\nonshppict` (an old
  format's copy) and metafiles are left out. Word: each `w:drawing`'s `a:blip r:embed`,
  or an old `w:pict`'s `v:imagedata r:id`, read from the part its relationship names, when
  it is a PNG, JPEG, GIF or WebP; its `wp:docPr descr` is the alt text.
- **Writing** (`pimble-app/src/import.rs`): every picture is stored first with the new
  `BackendCommand::StorePicture` (the `PutBlob` path, scaling included, answered in line),
  then the node's blocks go in with each picture as a canvas in the text, as any picture
  put in text is (docs/CANVAS_CONTRACT.md): `data["board:<id>"]` started from the picture
  (`BoardTxn::start_canvas`) and the atom naming it (`NodeDoc::adopt_canvas_urls`), in one
  update. A picture that cannot be stored is left out and the import goes on. It runs the
  same in the browser, through the router, so an encrypted store's import brings its
  pictures in as vault documents.
- Tests: `pimble-import` (`png_and_jpeg_pictures_become_images_and_a_metafile_is_left_out`,
  `a_paragraph_holding_only_a_picture_stays`,
  `a_drawings_picture_is_an_image_with_its_description`) and `pimble-app`
  `import_tests::imports_land_under_the_chosen_node` (an RTF with a PNG, end to end on a
  real server).
- **The MCP**: `attach_image` is not a tool of its own. Pictures are canvases
  (docs/MCP_CONTRACT.md): `insert_canvas` with `picture` (a file) puts a picture in a
  note's text and `create_canvas` with `picture` makes a canvas node of one, both through
  the same blob store. That is what this wave asked of the MCP.

### Left after waves 2 to 5

- No notification tells the app a picture arrived; an open note asks again on a timer
  (2 s doubling to a minute) until it does.
- The browser keeps the pictures it decrypted for the page's life only: a reload fetches
  them again.
- Import reads pictures embedded as `\pict` data. A picture a Mac RTF names as a file
  beside it (`\NeXTGraphic`, an `.rtfd` bundle, what Scrivener on the Mac can write) and a
  Word picture that is a metafile (`.emf`, `.wmf`) are left out.
- `haveBlobs`/`vaultListDocs` are asked about every named picture at every look after a
  reconcile (a listing per look on a vault link): fine for hundreds, not measured for tens
  of thousands.

## Later

- Sweeping unreferenced blobs.
- Attachments that are not images (PDFs, any file) on the same blob store.
- Resizing and captions (rinch image attrs).
- Thumbnails for large images.
