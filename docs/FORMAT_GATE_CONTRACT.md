# Format gate contract: upgrading without breaking a shared store

Status: **decided 2026-12-11; built (server side) 2026-12-11**, see "Built" at the end;
the app's banner and Update button (section 5) and the accounts service's version report
(section 7) are still to build. Joe asked for it: "What's a non-destructive
way to upgrade? For at least some of the time multiple people might be sharing the same
store on different versions? It's ok if older versions reject and force an upgrade." His
answers to its decisions are at the end.

## Why

Pimble is moving to yrs 0.28 (rinch moved in joeleaver/rinch#3293). yrs 0.28 writes integers with lib0's integer tag; yrs 0.27 reads that tag as a
float. Measured across the two versions side by side (the note
`yrs-0.28-mixed-versions.md` in the master session's notes folder, 2026-12-10):

- **0.37.1 and later read everything a 0.28 build writes correctly.** #45 made plugin data
  read a whole float as an integer; boards, sheets, discussions and rinch's attributes
  already took both kinds; fields, `custom` and timestamps are strings.
- **0.37.0 and earlier read integers in plugin data as floats.** The timeline's calendar
  then refuses to read; a plugin that resets to defaults when its settings do not parse
  would save over them.
- **No way of writing avoids it.** yrs 0.28 has no encoding for an ordinary integer that
  0.27 reads as an integer, so the fix is to keep old readers off, not to write
  differently.

This will not be the last change of format, so the mechanism is general: a number, carried
on every connection and recorded on every store, and a refusal an app knows how to show.

## 1. The document format number

- **A format** is what the documents of a store may contain, as a whole number. Today's is
  **1**. yrs 0.28's documents are **2**. The number moves only when a reader of the old
  format would misread a document of the new one; a new key that old readers ignore is not
  a new format.
- **Each build knows two numbers:** `reads`, the highest format it reads correctly, and
  `writes`, the format of what it writes. Today both are 1. A peer that announces nothing
  counts as `reads = writes = 1` (every build before this contract).
- `pimble_core::format::{READS, WRITES}` are the one place they are defined.

## 2. Carried on every connection

The number goes where the credentials already go, so no new round trip is needed and every
transport carries it the same way:

- **Client to server:** a `X-Pimble-Format: reads=2; writes=2; app=0.38.0` header on the
  WebSocket upgrade, and the same as a `pimble_format` query parameter (a browser
  WebSocket cannot set headers, which is why `access_token` is a query parameter too). The
  server's HTTP edge (`pimble-server/src/auth.rs`, beside the `Principal`) parses it into a
  `PeerFormat` in the request extensions; absent or unparsable is `1/1`.
- **Server to client:** `server_info` (`ServerInfoResponse`, `pimble-rpc/src/types/common.rs`)
  gains `formats: { reads, writes }`. A server that does not answer it, or answers without
  `formats`, counts as `1/1`. Every link already calls or can call `server_info` right after
  connecting.

Per connection:

| Connection | Sends the header | Reads `server_info.formats` | Notes |
| --- | --- | --- | --- |
| App to its local server (`backend.rs`, `local.rs`) | yes | yes | Same build or a newer server that took over (`local.rs` already compares versions and hands over); the numbers are carried so the rule has no exceptions. An older server that will not hand over (`local.rs`, `TooOld`) is shown as `UpdateRequired { by: Remote }`, not only as a version string. |
| Plain sync link (`sync_link/`) | yes | yes | Both ends are Pimble servers; either may be older. |
| Vault link to the hosted server (`vault_link/connection.rs`) | yes | yes | The hosted server cannot read ciphertext, so it trusts the format the writer's connection announces (section 3). |
| Relay: member to the owner's relay face, through `/api/v1/relay` | yes | yes | The accounts service today hands the owner's tunnel only the member's token (`relay.rs`, one `KIND_OPEN` frame whose payload is the JWT), so the face cannot see a header. A new tunnel adds `"formats": true` to its `{"serve": [...]}` hello; to such a tunnel the accounts service sends `KIND_OPEN_FORMAT` (payload: the member's `X-Pimble-Format` or `pimble_format` value, a newline, the token), and the tunnel puts the format on its loopback connection to the face as the header. An old tunnel still gets `KIND_OPEN`, whose payload it already reads. A member whose format is not passed on counts as 1/1, so a gap here refuses, never lets through. |
| Browser: page to its worker (`web/hub.js`) | no (a `MessagePort`, no upgrade) | no | Same build always: the worker and the page come from one service-worker build, so the build is the format. |
| Browser worker to the hosted server | yes (query parameter) | yes | It is the vault link's code in wasm. |
| MCP (`/mcp`, the stdio bridge) | no | no | The MCP tools run inside the server process and use its own build; the stdio bridge only pipes MCP's JSON, never document bytes, so an older bridge in front of a newer server cannot misread a store. Nothing to gate. |

## 3. A store records the highest format written to it

So that a member who comes back on an old version is refused **even while nobody else is
online**, the format is recorded with the store, not only judged between live peers.

- **Local stores (plain, vault replicas, relay twins):** `StoreManifest` gains `format`
  (default 1 when absent). yrs re-encodes whatever it saves, so every byte a build encodes
  (a document file, a `syncNodes` diff, a state, the update of its own edit or repair, a
  blob it encrypts) is in its `writes` format. A store's `format` therefore rises:
  - to this build's `writes` when it writes a document file, whatever the update that
    changed the document was: flushing an older peer's update merged here writes the
    file in this build's format;
  - to an update's own format when it is merged (`applyEdit`: the writing connection's
    `writes`; a link's inbound update: the remote's `writes`), before the update is
    announced to anyone.
  A store only *read* by a newer build (opened, listed, searched, nothing merged or
  written) stays at its format, and an older app that opens its folder keeps using it. The
  format never goes down: every path that writes the manifest (rename, root change, the
  folder merge, which already takes the higher `version`) keeps the higher `format` and
  `version`.
- **The old apps' existing check does the rest on disk.** Today's apps refuse to open a
  manifest whose `version` is not 3 or 4 (`pimble-store/src/local/open.rs`,
  `StoreError::UnsupportedFormat`). So when a store's `format` first becomes 2, the manifest's
  `version` becomes **5** too; a build that reads format 2 reads manifest 4 and 5. Every
  older app then refuses to open that store's folder: in 0.37.2 its row reads `could not
  open`, and its tooltip carries the old sentence ("predates the formats this version reads
  ... must be re-imported", which sends people to the wrong action and cannot be changed
  in old builds). It also leaves the store out of its saved open-store list
  (`state/stores.rs`), so after updating the person opens it again once with File > Open
  Store. This build's sentence for a manifest it does not read is
  "This store was written by a newer Pimble. Update Pimble to open it."
- **Hosted vault stores:** the hosted server keeps the same manifest for a vault store. It
  cannot see what the ciphertext holds, so it raises `format` to the `writes` of the
  connection that appends (`vaultAppend`) or stores a snapshot (`vaultSnapshot`), and it
  trusts that number: a client lying about
  its format only locks out older members, which it could also do by writing garbage.
- **Relayed stores:** the owner's relay twin is a local store with its own manifest, so the
  rule above applies to it; when the owner is offline a member is already plainly offline.
- **The accounts service** records nothing new about stores (`HostedStore` stays as it is):
  the hosted manifest is the hosted record, and a relayed store's record is on the owner's
  computer.

## 4. The refusal

The number judged is the store's **gate format**: the highest format of any byte a server
or link could send about the store. For a hosted vault store it is the store's `format`
(its bytes are its writers' ciphertext, relayed unchanged). For a local store it is the
higher of the store's `format` and this build's `writes`, since what this build sends is
either encoded by it or an update relayed as it came. A server refuses a connection's
access to a store whose gate format is above the connection's `reads`, and a link refuses
to send to a remote whose `reads` is below the store's gate format. So a build that writes
2 refuses an old client every local store, even one of format 1, and its links send
nothing to an old server; an old client keeps a hosted vault store until a newer writer's
append raises it.

- **Server side:** every store-scoped RPC (the same place `authorize` is called) answers
  JSON-RPC **-32012 `update_required`** with data `{ store_id, format, reads }` and the
  message "This store has changes from a newer Pimble. Update Pimble to keep working on it."
  The message is a whole sentence for logs and for apps that show a server's message as it
  is. Apps older than this contract do not know -32012 and do not show it: checked in
  0.37.2, a vault link (hosted store, a relayed store's member, an old browser tab's worker)
  and a plain link treat it as a dropped connection, show the store row's `offline` or
  `encrypted · offline` badge and retry with backoff (at most every 30 s); the sentence is
  in their log only. Their way up is the self-updater (section 7).
- **Subscriptions:** each subscription records the `reads` its connection announced. A
  store's format rises before the update that raised it is announced, and every
  notification is judged against the gate format as it is sent: a subscriber that no
  longer reads it is sent nothing and its subscription ends with the refusal's sentence
  (the same way a closed store ends one). Its next call is refused with -32012.
- **Several stores at once:** `search` with no stores named and `matchNodes` leave out a
  store the connection does not read, as they leave out one it may not read.
- **Client side (links):** a sync, vault or relay link whose store's gate format is above
  the remote's `reads` does not reconcile or send, checked at connect and again before
  each send; the link's state is `UpdateRequired { by:
  Remote }` with "The other side runs an older Pimble that cannot read this store's
  changes." This covers an old self-run server and an old owner's relay face.
- **Nothing is changed by a refusal**: no document is written, merged or dropped on either
  side; the refused side keeps everything it has, and syncs normally once it is updated.

## 5. How the app shows it

- **The link state** `UpdateRequired { by: This | Remote }` joins `Offline`, `Syncing`,
  `Synced` (`pimble-core/src/store.rs` `SyncState`, the app's store row badge and the
  Properties panel's place section). The row reads `update required`.
- **Desktop, `by: This`:** a banner over the store's panes and the status bar say "This
  store has changes from a newer Pimble." with **Update**:
  - if an update is already staged (`update_ready`), Update is "Restart to update to
    {version}" (`update.rs` `restart_to_update`);
  - otherwise Update runs `update::check_now` and becomes "Restart to update" once staged;
    an install the updater does not manage (not from `pimble --install`) links to the
    download page instead.
  The store's documents stay readable from disk only as far as this build reads them; it
  does not write to them.
- **Web, `by: This`:** the same banner; the page asks the service worker for the new build
  at once (`registration.update()`, not waiting for Update), and Update reloads once
  `pimble-update-ready` fires.
- **`by: Remote`:** no Update button; the sentence names whose Pimble is old when it is
  known (a folder computer's name, the store's owner for a relay).

## 6. Plain folder stores synced by a tool

A store kept in a folder that Dropbox, Syncthing or git moves between computers has no
server between the computers, so nothing can refuse a write as it happens. What is and is
not possible:

- **At open, yes, for every app already installed:** the manifest `version` 5 rule in
  section 3 makes every older app refuse to open the store.
- **While an older app already has the store open, no:** it keeps merging the folder's
  documents and writing its own; today's folder merge takes the higher manifest `version`,
  so it does not lower the store's, but it does not stop. Its documents are format-1
  writes, which newer apps read; what it misreads (section "Why") it can write back wrong.
- **Warning, yes:** each computer already writes `computers/<id>.json` with its version, and
  a newer app already says "X runs Pimble Y, which can write over changes made here in this
  folder. Please update Pimble on X." (`pimble-core/src/store.rs`). It gains `reads` and
  `writes`, and a newer app that sees a computer whose `reads` is below the store's
  `format` says so in the same sentence, before it writes the first format-2 document
  when it can. It writes anyway: nothing here waits for another computer.

## 7. One release: the gate and the move together

There is no waiting for devices to update (Joe, 2026-12-11: "we don't wait, ever"). The
gate and yrs 0.28 ship in **one release**, which announces `reads = 2, writes = 2`. That
works without a release before it because a peer that announces nothing already counts as
`reads = 1` (section 1): every app built before this contract is an old reader the moment
the new release is out, and it is refused wherever a store it would misread is involved.

- **A store becomes format 2** (and its manifest `version` 5) at the first document a new
  build writes to it: an edit, an update a link brings in or a client sends (flushed, it
  is re-encoded in format 2), a repair; and at once when an update written in 2 is merged.
  A store only read by a new build stays format 1, and old apps that open its folder keep
  using it; nothing in it can be misread. An old app connected to a new build's server is
  refused every local store there, since everything that server sends is in format 2.
- **Hosted and relayed stores:** the hosted server deploys with the release (docs/DEPLOY.md),
  so it is never older than the newest desktop or the web app. From the first append by a
  new build, an old member's every store-scoped call is refused (section 4). The accounts
  service deploys with the hosted server, so it understands a new tunnel's
  `"formats": true` before any new tunnel connects; were it older, new members of a format-2
  relayed store would be refused (counted 1/1), never let through.
- **Self-run servers on plain links:** a new link to an old server refuses to send
  (`UpdateRequired { by: Remote }`); an old link to a new server is refused by it.
- **Folder stores:** an old app refuses to open a manifest-5 store at its next open
  (section 6, with the one risk that remains).
- **The web app** deploys with the hosted server, so its page and worker are never older
  than the server. An open tab whose page predates the deploy is refused like any old
  client, and its service worker offers the new build (section 5).

### The way up for a refused app

- **Desktop, installed with `pimble --install` (every download since the self-updater):**
  the updater runs on its own thread whatever the stores and links are doing: 30 s after
  start, then hourly, it reads the release feed, stages the new release and shows **Restart
  to update to {version}** in the status bar; one click installs it and restarts (checked in
  0.37.2, `update.rs`, `app/shell.rs`). So an old app that is refused is offered the release
  that refused it within the hour, without being told why it went offline. This is the
  upgrade path for pre-gate apps, and it needs no release before the move.
- **Desktop, from this release on:** the refusal is shown and explained (section 5), and
  Update goes through the same updater.
- **Desktop, not installed by the updater** (a development build, a copy run from where it
  was unpacked): it never updates itself and says so in Help > About. Its owner updates by
  hand; pre-gate builds show only `offline` or `could not open`.
- **Web:** never older than the server, except a tab left open across a deploy. Its worker
  is refused like any old client; the new service worker posts `pimble-update-ready` and
  the page says "A new version of Pimble is ready: reload the page to use it." A pre-gate
  page asks for the new worker only when it starts, so a tab open for days may show only
  `encrypted · offline` until the browser checks on its own or the tab is reloaded. From
  this release on, the page asks again when it is refused (section 5).
- **Not done: a point release before the move** that only teaches 0.37.x to explain the
  refusal. It would reach the same apps the updater reaches, and those are offered the move
  itself within the hour anyway.

### Version reporting (diagnosis, not a gate)

The accounts service records, per account and device, the app version and formats from
`X-Pimble-Format` on each `/api/v1/token` request, kept 30 days and visible to the operator
(Joe, 2026-12-11). It answers "who is still on an old version" when someone reports a
refusal; nothing waits on it and nothing is refused because of it. It is account data about
devices, never store content.

## What follows CLAUDE.md

- **Everything co-editable:** nothing here copies, projects or interprets a document; the
  format is a property of the store, and a refusal only withholds access.
- **Nothing hosted as a side effect:** the hosted manifest's `format` is kept for stores
  already hosted at the person's request; relayed and folder stores record it on their own
  computers. The version report (section 7) is account data about devices, never store
  content.

## Decisions (Joe, 2026-12-11)

1. **Version reporting on `/api/v1/token`:** yes, kept 30 days ("your recommendation"); for
   diagnosis only (section 7).
2. **No waiting:** "we don't wait, ever, we can't have that model. we need an upgrade path,
   or a new-version blocker, or _something_, but no waiting." The gate and the move ship in
   one release (section 7).
3. **Gate per store:** "whole store". One number in the manifest, so a store never holds a
   mix an old reader half-reads.
4. **The folder-store risk is accepted** (section 6): "we can accpet the dropbox risk for
   now, let's continue". An old app that already has a folder store open when a new one
   writes format 2 to it keeps writing until it restarts; only 0.37.0 and earlier misread
   anything (integers in plugin data), and at its next open it is refused.

## Built (server side, 2026-12-11)

- `pimble_core::format`: `READS = 2`, `WRITES = 1` (this build reads 2, writes 1 until the
  yrs 0.28 move raises it), `Formats`, `PeerFormat` (`reads=2; writes=1; app=0.38.0`;
  absent or unparsable is 1/1). A server's formats are `ServerConfig::formats`
  (`StoreManager::with_formats`), so tests run a build that writes 2 beside one that reads 1.
- Every connection announces: `PimbleClient` (header on the desktop, `pimble_format` query
  in the browser), sync and vault links, a link to a remote, the relay tunnel's loopback to
  the face. `auth.rs` reads the header, then the query, into the request's extensions;
  `serverInfo` answers `formats`.
- Manifest: `format` (absent = 1), raised by `LocalStore::write_node` to the build's
  `writes` before a document file is written (a store created by a build writing 2 is of
  format 2 from its root's file: `LocalStore::create_on` takes the manager's `writes`),
  and by `apply_node_update_from` to the update's format (`handler::Writer`: the
  `applyEdit` connection's `writes`, or a link's remote's) before the merge is announced;
  the first raise to 2 writes version 5; open takes 3, 4 and 5 and refuses a store above
  this build's `reads` with "This store was written by a newer Pimble. Update Pimble to
  open it." Every manifest write keeps the higher format and version
  (`StoreManifest::keep_highest_format`). A vault store rises to the writing connection's
  `writes` on `vaultAppend` and `vaultSnapshot`, before the entry is stored or announced.
- Refusal: `handler::format_gate::require_readable` beside every store-scoped `authorize`,
  against the gate format (`StoreManager::gate_format`: a vault store's format, a local
  store's format or this build's `writes`, whichever is higher); -32012 with
  `{store_id, format, reads}`. Calls that do not cross the HTTP edge (the server's own,
  in-process) carry no announcement and are this build. `search` and `matchNodes` leave
  out the stores the caller does not read.
- Subscriptions: each sink keeps its connection's `reads`; `Delivery::format` is the gate
  format as a notification is sent, and `SubscriptionRegistry::send_to` ends (with the
  refusal's sentence) every sink that reads less, before sending it anything.
- Links: read the remote's `serverInfo.formats` at connect, and judge before every send,
  against the store's gate format (so a link of a build writing 2 sends nothing to a
  remote reading 1, whatever the store's format); above the remote's `reads` they
  reconcile and send nothing (`UpdateRequired { by: Remote }`); a remote's -32012 (or its
  ending the link's subscription with it, then refusing the reconnect) is
  `UpdateRequired { by: This }`. Receiving from an older remote is not judged. Either way the link **stops** and does
  not retry on its own: it starts again when the store's link is started again (the app
  restarting, the store reopened, `setStoreSync`). A stopped vault link keeps recording
  local changes for the next start. An older local server that will not hand over
  (`local.rs`, `TooOld`) is `UpdateRequired { by: Remote }`.
- Relay: the tunnel's `serve` says `"formats": true`; the accounts service then opens a
  member with kind `4` (`format\ntoken`) and the tunnel passes the format to the face as
  the header; a tunnel that did not say so still gets kind `1`.
- Folder stores: `computers/<id>.json` carries `reads`/`writes`; a computer whose `reads` is
  below the store's format gets a sentence in the store's warnings.
- Known limits: blob RPCs are not gated (opaque bytes, no document format). A vault
  link's inbound blob is taken to be in its hosted server's `writes` (the hosted server
  does not know an append's writer format once stored), an upper bound while the hosted
  server is never older than a client.

