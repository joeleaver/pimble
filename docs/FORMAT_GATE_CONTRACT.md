# Format gate contract: upgrading without breaking a shared store

Status: **proposed 2026-12-10, not built.** Joe asked for it: "What's a non-destructive way
to upgrade? For at least some of the time multiple people might be sharing the same store
on different versions? It's ok if older versions reject and force an upgrade." The
decisions this needs from him are listed at the end; nothing else here has been reviewed.

## Why

Pimble is moving to yrs 0.28 (joeleaver/rinch#3293, kept as a draft until this is
settled). yrs 0.28 writes integers with lib0's integer tag; yrs 0.27 reads that tag as a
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
| App to its local server (`backend.rs`, `local.rs`) | yes | yes | Same build or a newer server that took over (`local.rs` already compares versions and hands over); a gate never fires here in practice, but the numbers are carried so the rule has no exceptions. |
| Plain sync link (`sync_link/`) | yes | yes | Both ends are Pimble servers; either may be older. |
| Vault link to the hosted server (`vault_link/connection.rs`) | yes | yes | The hosted server cannot read ciphertext, so it trusts the format the writer's connection announces (section 3). |
| Relay: member to the owner's relay face, through `/api/v1/relay` | yes | yes | The accounts service pipes the member's connection to the owner's tunnel; it must pass the member's `pimble_format` on in the pipe's opening message so the face sees it (it stores nothing). To verify in `relay.rs` `member_connection` and `relay_tunnel.rs` when built. |
| Browser: page to its worker (`web/hub.js`) | yes | yes | Same build always (the worker and the page come from one service-worker build). |
| Browser worker to the hosted server | yes (query parameter) | yes | It is the vault link's code in wasm. |
| MCP (`/mcp`, the stdio bridge) | no | no | The MCP tools run inside the server process and use its own build; the stdio bridge only pipes bytes. Nothing to gate. |

## 3. A store records the highest format written to it

So that a member who comes back on an old version is refused **even while nobody else is
online**, the format is recorded with the store, not only judged between live peers.

- **Local stores (plain, vault replicas, relay twins):** `StoreManifest` gains `format`
  (default 1 when absent). A server raises it when it writes a document of a higher format:
  its own edits, `applyEdit` from a client, an update a link brings in, a repair. It never
  lowers it.
- **The old apps' existing check does the rest on disk.** Today's apps refuse to open a
  manifest whose `version` is not 3 or 4 (`pimble-store/src/local/open.rs`,
  `StoreError::UnsupportedFormat`). So when a store's `format` first becomes 2, the manifest's
  `version` becomes **5** too; a build that reads format 2 reads manifest 4 and 5. Every
  older app then refuses to open that store's folder, with its old sentence ("predates the
  formats this version reads ... must be re-imported", which is wrong in this direction and
  cannot be changed in old builds). This build's sentence for a manifest it does not read is
  "This store was written by a newer Pimble. Update Pimble to open it."
- **Hosted vault stores:** the hosted server keeps the same manifest for a vault store. It
  cannot see what the ciphertext holds, so it raises `format` to the `writes` of the
  connection that appends (`vaultAppend`), and it trusts that number: a client lying about
  its format only locks out older members, which it could also do by writing garbage.
- **Relayed stores:** the owner's relay twin is a local store with its own manifest, so the
  rule above applies to it; when the owner is offline a member is already plainly offline.
- **The accounts service** records nothing new about stores (`HostedStore` stays as it is):
  the hosted manifest is the hosted record, and a relayed store's record is on the owner's
  computer.

## 4. The refusal

A server refuses a connection's access to a store whose `format` is above the
connection's `reads`, and a link refuses to send to a remote whose `reads` is below the
store's `format`:

- **Server side:** every store-scoped RPC (the same place `authorize` is called) answers
  JSON-RPC **-32012 `update_required`** with data `{ store_id, format, reads }` and the
  message "This store has changes from a newer Pimble. Update Pimble to keep working on it."
  The message is a whole sentence because apps older than this contract do not know
  -32012: wherever they show a server's message as it is, it reads right; where they do
  not, they show the link as offline and retry (not yet checked per old version).
- **Client side (links):** a sync, vault or relay link whose store's `format` is above the
  remote's `reads` does not reconcile or send; the link's state is `UpdateRequired { by:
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
- **Web, `by: This`:** the same banner; Update asks the service worker to fetch the new
  build (`registration.update()`), and when `pimble-update-ready` fires, it reloads.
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
  when it can (it will not wait for the other computer: that could be for ever).

## 7. The rollout

1. **Release N (the understanding).** Builds announce `reads = 2, writes = 1`, read manifest
   4 and 5, record `format`, refuse and show `update_required`, and report versions
   (below). It refuses nothing in practice: every store is format 1, and N reads format 2 for
   real (0.37.1 and later already do; N adds the gate, not the reading).
2. **Wait until the devices that share stores run N or later.** How we see it:
   - **Hosted and relayed stores:** the accounts service records, per account and device,
     the app version from `X-Pimble-Format` on each `/api/v1/token` request (every signed-in
     device mints a token at least hourly; a member of a relayed store too). An operator
     query lists, per hosted or relayed store with members, the devices seen in the last 30
     days and their versions. This is account data, not store content (decision 1).
   - **Folder stores:** the `computers/*.json` versions, shown in Properties.
   - **Self-run servers on plain links:** not visible centrally; their owners are told in
     the release notes.
   - Stop waiting when no device seen in the last 30 days reports below N, or when Joe
     decides the stragglers will be refused (decision 2).
3. **Release N+1 (the move).** yrs 0.28; `writes = 2`. A store becomes format 2 (and
   manifest 5) at the first document an N+1 build writes to it. From then on older peers are
   refused as in section 4, and see a sentence even if they predate N.

The hosted server and the web app deploy with each release (docs/DEPLOY.md), so the
hosted server is never older than the newest desktop.

## What follows CLAUDE.md

- **Everything co-editable:** nothing here copies, projects or interprets a document; the
  format is a property of the store, and a refusal only withholds access.
- **Nothing hosted as a side effect:** the hosted manifest's `format` is kept for stores
  already hosted at the person's request; relayed and folder stores record it on their own
  computers. The version report in step 2 is account data about devices, never store
  content (decision 1).

## Decisions for Joe

1. **Version reporting on `/api/v1/token`** (the app version and formats per device, kept
   by the accounts service, visible to the operator). Recommended: yes, kept 30 days; it is
   the only way to know when step 2 is done for hosted and relayed stores.
2. **When to stop waiting.** Recommended: no device of a sharing account seen in 30 days
   below N; stragglers after that are refused with the sentence and update.
3. **Gate per store, not per document.** Recommended: per store (one number in the
   manifest), so a store never holds a mix an old reader half-reads.
4. **Release N is the next minor release**, and N+1 the one after, at least the wait of
   step 2 later.
