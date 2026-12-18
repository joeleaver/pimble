# Format gate contract: upgrading without breaking a shared store

Status: **decided 2026-12-11; built (server side) 2026-12-11; writes 2 with the move to yrs
0.28 (joeleaver/pimble#55)**, see "Built" at the end;
the app's banner and Update button (section 5) and the accounts service's version report
(section 7) are still to build. Joe asked for it: "What's a non-destructive
way to upgrade? For at least some of the time multiple people might be sharing the same
store on different versions? It's ok if older versions reject and force an upgrade." His
answers to its decisions are at the end.

## In brief: the format gate as built (2026-12-11) (moved from `CLAUDE.md` 2026-12-17)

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
  - to an update's own format when it is merged, before the update is announced to
    anyone. **The format travels with the bytes:** every message that carries document
    bytes states the format of the store they came from (`applyEdit`, `vaultAppend` and
    `vaultSnapshot` requests, `storeChanged` notifications, `syncNodes` and `vaultFetch`
    answers carry `format`). The sender reads it after it read the bytes; formats only
    rise, so it covers them. A receiver takes the bytes to be of the stated format, never
    below the sender's `writes` (absent counts as 1: an app from before the gate states
    nothing and writes 1). So bytes relayed unchanged through a chain of servers keep
    their format at every hop: a server whose build writes 1 but whose store a newer
    writer raised states 2 on what it relays, and the next store rises to 2 too.
  A store only *read* by a newer build (opened, listed, searched, nothing merged or
  written) stays at its format, and an older app that opens its folder keeps using it. The
  format never goes down: every path that writes the manifest (rename, root change, the
  folder merge, which already takes the higher `version`) keeps the higher `format` and
  `version`.
- **A manifest that cannot be written for now** (another program holds the file): the
  format stands raised in memory, so the gate judges by it and the edit is announced like
  any. Every document write tries the manifest first and is not made until it is written,
  so the folder never holds a document its manifest does not name.
- **The old apps' existing check does the rest on disk.** Today's apps refuse to open a
  manifest whose `version` is not 3 or 4 (`pimble-store/src/local/open.rs`,
  `StoreError::UnsupportedFormat`). So when a store's `format` first becomes 2, the manifest's
  `version` becomes **5** too; a build that reads format 2 reads manifest 4 and 5. Every
  older app then refuses to open that store's folder: in 0.37.2 its row reads `could not
  open`, and its tooltip carries the old sentence ("predates the formats this version reads
  ... must be re-imported", which sends people to the wrong action and cannot be changed
  in old builds). It does not drop the store from `state.json`'s `open_stores` (0.37.2
  rewrites that list only when a store opens or closes), so after updating the store
  opens again on its own (observed 2026-12-11 on the local stack). This build's sentence for a manifest it does not read is
  "This store was written by a newer Pimble. Update Pimble to open it."
- **Hosted vault stores:** the hosted server keeps the same manifest for a vault store. It
  cannot see what the ciphertext holds, so it raises `format` to what the connection that
  appends (`vaultAppend`) or stores a snapshot (`vaultSnapshot`) states, never below its
  `writes`, and it trusts that number: a client lying about its format only locks out
  older members, which it could also do by writing garbage. A new build that joins a
  hosted store (`cloud-add-hosted`, "Add Hosted Store...") raises it to format 2 at once,
  before the person writes anything (observed 2026-12-11 on the local stack).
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
  the remote's `reads` does not reconcile or send. It is judged at connect and at every
  send of document bytes, after the bytes were read, in the one place each link sends
  them (a plain link's `applyEdit`, a vault link's `vaultAppend` and `vaultSnapshot`), so
  a store that rises during a reconcile sends nothing more. The judged format is the one
  stated on the send. The link's state is `UpdateRequired { by: Remote }` with "The other
  side runs an older Pimble that cannot read this store's changes." This covers an old
  self-run server and an old owner's relay face. Receiving is not judged by the link:
  the remote judges what it sends by the `reads` this side announced, and the link
  raises its store to the stated format before merging.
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
  `pimble-update-ready` fires. Update asks again and waits for the answer (at most 20 s,
  `PimbleHub.checkForUpdate`): a new build that took over is reloaded into; with no
  service worker (a private window, a refused registration), nothing newer in it, a
  failure or no answer, the page reloads for the newest page the network has, noting its
  own build in `sessionStorage`. When that reload brings the same build back, the banner
  says "No newer Pimble is available here yet." beside Update, which works again; only a
  click reloads, so there is no loop.
- **Desktop, a check that finds nothing:** the sentence beside Update says so ("No newer
  Pimble is available yet.", or why the check failed), and Update works again.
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

- `pimble_core::format`: `READS = 2`, `WRITES = 2` (the gate's own build wrote 1; the move to
  yrs 0.28, #55, raised it in the same release, section 7), `Formats`, `PeerFormat`
  (`reads=2; writes=2; app=0.38.0`;
  absent or unparsable is 1/1). A server's formats are `ServerConfig::formats`
  (`StoreManager::with_formats`), so tests run a build that writes 2 beside one that reads 1.
- Every connection announces: `PimbleClient` (header on the desktop, `pimble_format` query
  in the browser), sync and vault links, a link to a remote, the relay tunnel's loopback to
  the face. `auth.rs` reads the header, then the query, into the request's extensions;
  `serverInfo` answers `formats`.
- Manifest: `format` (absent = 1), raised by `LocalStore::write_node` to the build's
  `writes` before a document file is written (a store created by a build writing 2 is of
  format 2 from its root's file: `LocalStore::create_on` takes the manager's `writes`),
  and by `apply_node_update_from` to the update's format (`handler::Writer`, from
  `Formats::format_of`: the format the sender stated, never below its `writes`) before
  the merge is announced;
  the first raise to 2 writes version 5; open takes 3, 4 and 5 and refuses a store above
  this build's `reads` with "This store was written by a newer Pimble. Update Pimble to
  open it." Every manifest write keeps the higher format and version
  (`StoreManifest::keep_highest_format`). A vault store rises to the stated format of a
  `vaultAppend` or `vaultSnapshot` (never below the connection's `writes`), before the
  entry is stored or announced.
- Stated formats (`format: Option<u32>`, absent on the wire when `None`):
  `ApplyEditRequest`, `VaultAppendRequest`, `VaultSnapshotRequest`,
  `StoreChangedNotification`, `SyncNodesResponse`, `VaultFetchResponse`. A server states
  the store's gate format: on a notification as it is delivered (`Delivery::format`), on a
  `syncNodes` or `vaultFetch` answer after the bytes were read (`format_gate::stamp`, also
  the judgement, run again then).
- Refusal: `handler::format_gate::require_readable` (`stamp`) beside every store-scoped `authorize`,
  against the gate format (`StoreManager::gate_format`: a vault store's format, a local
  store's format or this build's `writes`, whichever is higher); -32012 with
  `{store_id, format, reads}`. Calls that do not cross the HTTP edge (the server's own,
  in-process) carry no announcement and are this build. `search` and `matchNodes` leave
  out the stores the caller does not read.
- Subscriptions: each sink keeps its connection's `reads`; `Delivery::format` is the gate
  format as a notification is sent, and `SubscriptionRegistry::send_to` ends (with the
  refusal's sentence) every sink that reads less, before sending it anything. A
  subscription registered while the store rose (judged at 1, registered after the raise
  was delivered) is ended at once (`end_subscriptions_risen_past`).
- Links: read the remote's `serverInfo.formats` at connect (`format_link::check_remote`),
  and judge every send in one place per link, `format_link::outbound_format`, called by
  `sync_link::reconcile::send_edit` (every `applyEdit` a plain link makes, reconcile and
  live) and `vault_link::outbound::append_blob` and `upload_snapshot`, after the bytes
  were read: the store's gate format (so a link of a build writing 2 sends nothing to a
  remote reading 1, whatever the store's format), stated on the send. Above the remote's
  `reads` nothing is sent (`UpdateRequired { by: Remote }`); a remote's -32012 (or its
  ending the link's subscription with it, then refusing the reconnect) is
  `UpdateRequired { by: This }`. Inbound bytes (a notification, a `syncNodes` or
  `vaultFetch` answer) are merged at `remote.format_of(stated)`. Either way the link **stops** and does
  not retry on its own: it starts again when the store's link is started again (the app
  restarting, the store reopened, `setStoreSync`). A stopped vault link keeps recording
  local changes for the next start. An older local server that will not hand over
  (`local.rs`, `TooOld`) is `UpdateRequired { by: Remote }`.
- Relay: the tunnel's `serve` says `"formats": true`; the accounts service then opens a
  member with kind `4` (`format\ntoken`) and the tunnel passes the format to the face as
  the header; a tunnel that did not say so still gets kind `1`.
- Folder stores: `computers/<id>.json` carries `reads`/`writes`; a computer whose `reads` is
  below the store's format gets a sentence in the store's warnings.
- Tests: `crates/pimble-server/tests/format_gate.rs`, among them a store that rises
  while a reconcile pushes to a remote from before the gate, and a newer edit relayed
  down a chain of two gate servers to an old subscriber.
- Known limits: blob RPCs are not gated (opaque bytes, no document format). The answers
  of other RPCs that carry document bytes to an app (`getNode`, `getNodes` and the like)
  are judged at the start of the call and carry no stated format: a store that rises
  between that judgement and the read can answer one old app's call with bytes of the
  new format, after which its next call is refused and its subscription ended. Only apps
  read those answers; links use `syncNodes` and `vaultFetch`, judged after the read. It
  can happen only where a server's own `writes` is below its store's format: in the
  shipping release (reads 2, writes 2) every store's gate format is at least 2, so an old
  app is refused at the start of every call. A future build that reads ahead of what it
  writes must close it (state the format on those answers too).
  `NodeContentChangedNotification` carries no format: only apps consume it, and their
  subscription is ended when the store rises past them. A receiver takes a stated format
  as given; one above its own `reads` cannot arrive while senders gate on what each side
  announced, so it is not refused again on receipt. A
  vault blob is taken to be of the format the hosted store held when it was sent, an
  upper bound (the hosted server does not keep each append's own format).


## Built (app side and version reporting, 2026-12-11)

- **A refused call names its store.** `pimble_client::ClientError::UpdateRequired { data,
  message }` (a -32012 whose data parses as `UpdateRequiredData`), `ApiError::UpdateRequired
  { store }`; `pimble_api::rpc::Connector::update_required` is told the store of every
  refused call (`RpcBackend::err`), and the desktop's and the browser's connectors send
  `BackendEvent::UpdateRequired { store_id }`. The app keeps those stores in
  `AppStore::update_refused` until it is updated. A plugin reads the refusal as before, a
  `Server` error of code -32012 (the ABI did not change).
- **Which stores, and the words:** `crates/pimble-app/src/update_required.rs`. A store needs
  `This` updated when a call about it was refused, else whatever its link's state says.
  `by: Remote` names the owner for a store reached through the relay ("ann@...'s computer
  runs an older Pimble ...") and the server's host for a plain link; a hosted store's other
  side is Pimble Cloud, never the old one, so it gets the plain sentence. A folder store's
  old computer is the sentence in the store's warnings (section 6), not a link state.
- **Banner and status bar:** each pane whose document's store needs an update shows the
  sentence above its content (`pane_view/pane.rs`, `pimble-pane__update-required`), and the
  status bar shows it for the first such store, `This` before `Remote`. With `by: This`
  both offer **Update** (`update_required::action`): desktop "Restart to update to
  {version}" when a release is staged, "Looking for the update..." while a check runs, the
  download page (`https://pimble.app/download.html`) when the updater does not manage this
  copy, else "Update", which runs `update::check_now`; browser "Update" asks the service
  worker again and reloads when the new build is ready, "Reload to update" once it is. The
  status bar's own "Restart to update" hides while the update-required line offers it.
  Editors are not locked: what this device writes stays here and on every peer that reads
  it.
- **The browser asks at once:** the first refusal (or a link in `UpdateRequired { by:
  This }`) calls `PimbleHub.checkForUpdate()` (`web/hub.js`: the service worker
  registration's `update()`), once per page; `pimble-update-ready` reaches the app as
  `BackendEvent::WebUpdateReady { build }`, which sets `update_ready`, says so in the status
  bar and reloads if Update was clicked.
- **A store a newer Pimble wrote:** `openStore` answers -32012 with the store's id and
  `StoreManifest::TOO_NEW`; `StoreOpenFailed` carries `update_required`, the saved store's
  row reads `update required` (tooltip: the sentence) with the same Update beside it, and
  the store stays in the saved open-store list so it opens after the update.
- **Version reporting:** `pimble-server`'s `cloud::mint_token` sends `X-Pimble-Format`
  (`HttpRequest::headers`, sent by the desktop's reqwest and the worker's fetch alike). The
  accounts service records it on every `/api/v1/token` (`crates/pimble-cloud/src/devices.rs`,
  type `DeviceVersion` in `schema.rhype`): one row per device (a session), `app` "" and
  1/1 for a build that says nothing, forgotten hourly once unseen for 30 days. A failure to
  record is logged and the token is minted all the same. The operator reads it with
  `pimble-cloud --device-versions` against the database `RHYPEDB_ADDR` names
  (docs/DEPLOY.md).
- **Tests:** `pimble-client`/`pimble-api` error tests, `format_gate.rs`
  `opening_a_store_a_newer_pimble_wrote_is_an_update_required_naming_it`, `pimble-server`
  `cloud::sessions` `a_token_request_says_this_builds_formats`, `pimble-app`
  `update_required` and `state::stores` tests, `pimble-cloud` `devices` unit tests and the
  integration test `devices::a_token_request_records_the_pimble_its_device_runs`.
