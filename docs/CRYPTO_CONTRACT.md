# Crypto contract, phase 2a: end-to-end encryption for hosted stores

Status: code done 2026-09-16 (branch `cloud/phase-1`), verified end to end by the PM in a
browser through trunk's proxies against the real four-process stack; deployed to
pimble.app 2026-09-16 (rinch PR #791 merged the same day).
Decided with Joe 2026-09-15: encryption is important and comes first, before sharing.
Assumptions Joe has not overruled: local store files stay unencrypted on disk; signup
issues a recovery code. Decided 2026-09-16: the store display name stays plaintext (listed under visible
metadata). Decisions made during the work: the mode
field is `sync_mode` (`Store.kind` already means the store's own kind); `cloudAddHostedStore`
starts from an empty replica; the accounts service's `rpc_url` only resolves behind an
edge that routes `/rpc`, so the interop test runs a tiny proxy; `run_on_main_thread` from
the main thread runs synchronously, so "defer past the menu close" uses a zero timer.

## In brief: end-to-end encryption as built (phase 2a, code 2026-09-16, since deployed) (moved from `CLAUDE.md` 2026-12-17)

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
  `cloud-*` commands. The desktop sign-in UI was built the same day
  (docs/DESKTOP_ACCOUNT_CONTRACT.md).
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


## Goal

A person signs up, signs in on the desktop, and hosts a store on Pimble Cloud. Every byte of
node content and tree structure that leaves their machine is encrypted with keys only their
devices hold. Pimble Cloud stores ciphertext (hosted tier) or, later, relays it without
storing it (relay tier); it never holds a key. The web app decrypts in the browser after
the person unlocks their account with their password. A second device signs in, receives
the wrapped keys, and replicates the store. Sharing (phase 2b) reuses the same key
envelopes with per-share keys.

## Threat model, stated plainly

- Protects against: anyone reading the hosted server's disk or database, a passive or
  breached Pimble Cloud, and Pimble Cloud's own operator reading content.
- Does not protect against: a malicious Pimble Cloud serving a tampered web app to a
  browser (the desktop app is not subject to this), key substitution by a malicious server
  on first contact (member public keys are trusted on first use through the accounts
  service in this phase; envelopes are signed so later substitution is detectable), or a
  compromised device.
- Metadata visible to the server: account emails, store ids, **store display names**
  (Joe, 2026-09-16: not worth encrypting), node ids, document ids, blob sizes and timing,
  membership. Node titles are inside the encrypted tree document.

## Primitives (crate `pimble-crypto`, pure Rust, native and wasm32, no I/O, no async)

The PM has landed the API as a skeleton in `crates/pimble-crypto/src/lib.rs`; agent K fills
it in. Everyone else codes against the skeleton's signatures, which are the contract.

| Purpose | Choice |
| --- | --- |
| Password to keys | Argon2id, 32 MiB, 3 passes, 1 lane (web-tolerable), 16-byte salt per user; 64 bytes out, split by HKDF-SHA256 into `auth_key` (sent to the server as the password) and `kek` (never leaves the client) |
| Symmetric encryption | XChaCha20-Poly1305, 24-byte random nonce, associated data as stated per use |
| Account keypairs | X25519 for key wrapping, Ed25519 for signing envelopes |
| Key wrapping | X25519 ECDH with an ephemeral sender key, HKDF-SHA256 to a wrapping key, XChaCha20-Poly1305; the envelope is signed by the sender's Ed25519 key |
| Recovery | 20 random bytes as a 32-character base32 code shown once at signup (`XXXX-XXXX-…`), Argon2id with its own salt to a second KEK that wraps the same account keys |
| Randomness | `rand` with the `getrandom` js feature on wasm |
| Encoding | binary for blobs (the layout below); JSON with base64url for envelopes and key blobs, all versioned with `v: 1` |

**Blob layout** (what the server stores and relays; `pimble_crypto::Blob`):
`b"PB"` · version `u8 = 1` · key id 16 bytes (UUID) · nonce 24 bytes · ciphertext. The
associated data is `"{store_id}/{doc_id}"` so a blob cannot be replayed into another
document. The plaintext of a content blob is a yrs update (`encode_update_v1`) or, for a
snapshot, a full state update (`encode_state_as_update_v1` against an empty state vector).
The tree document's blobs are the same for the store document.

**Parts** (added 2026-11-18, docs/SYNC_LIMITS_CONTRACT.md): a snapshot or an update larger
than 8 MiB of plaintext (`pimble_rpc::vault::PART_BYTES`) is cut into parts of at most
that, each sealed as a blob of its own under the same key with the associated data
`"{store_id}/{doc_id}#{index}/{count}/{group}"` (`pimble_crypto::blob_part_aad`; `group`
is a UUID per snapshot or append). The blob layout and its version byte are unchanged: a
part never opens under a document's whole-blob associated data, so a reader from before
parts fails to decrypt it (it logs and skips the entry, its cursor stops in front of it,
and it never applies or snapshots past a fragment), and a part never opens as another
index of its group or as a part of another group.

**Client-derived login.** The server never sees the password. Signup sends
`auth_key` (base64url) which the server hashes again with argon2id at rest, exactly as it
hashes passwords today; login sends `auth_key`. `GET /api/v1/kdf?email=…` returns the
user's salt and parameters, and for an unknown email a deterministic decoy salt
(HMAC-SHA256 of the lowercased email under a server secret) so the endpoint reveals
nothing. The recovery code derives its own KEK and is the only way back in without the
password.

## Data model additions

**Accounts service (RhypeDB):**

- `User`: `kdf_salt`, `kdf_m_cost`, `kdf_t_cost`, `kdf_p_cost`, `public_encryption_key`,
  `public_signing_key`, `account_key_blob` (JSON string: the account private keys wrapped
  under the password KEK), `recovery_salt`, `recovery_key_blob` (the same keys wrapped
  under the recovery KEK). Existing keyless users (the two smoke accounts) are deleted.
- `HostedStore`: `kind` (`plain` | `vault`).
- `KeyGrant`: `user`, `store`, `key_id`, `envelope` (JSON `KeyEnvelope`), plus the
  denormalized scalar ids the crate already uses for lookups. One per (user, store, key
  id). Rotation adds a new key id and new envelopes; old ones stay so old blobs decrypt.

**Pimble server, a store of kind `vault`** (`Store.kind`, new in `pimble-core`, default
`plain` for every existing serialized store): no `StoreDocument`, no `ContentDoc`, no
search index. Only the vault RPCs below apply; every other store-scoped RPC answers a new
error `-32005 encrypted_store` ("this store is encrypted; use the vault API"). On disk:
`<store>/vault/{doc_id}/log` (append-only, length-prefixed `seq u64 | len u32 | blob`) and
`<store>/vault/{doc_id}/snapshot` (`seq u64 | blob`), with an in-memory index of offsets
built at open. `doc_id` is a node id, or the literal `tree`. Since 2026-11-18 a log record
that is one part of a group sets the high bit of `len` and carries `index u32 | count u32 |
group (16)` before its blob, and a snapshot stored in parts is `seq u64 | "PP" | count u32 |
group (16) | (len u32 | blob)*` (a whole one's blob starts `PB`). A group whose tail never
reached the disk is cut off at open, as a truncated record is.

**Pimble server, the desktop side** (`sync.json` gains `mode: "vault"` and a per-document
`last_seq` map; the local store itself stays `plain` on disk): the local keystore is
`<config dir>/pimble/keys.json`, mode 0600, holding the unwrapped account keys and the
unwrapped store keys by (store id, key id), written after sign-in. Moving the unwrapped
material to the OS keychain is a follow-up, not this phase.

## RPCs (landed by the PM in `pimble-rpc`; B implements them in `pimble-server`)

| Method | Auth | Behaviour |
| --- | --- | --- |
| `createStore { path, name, kind?, store_id? }` | Service | `kind` defaults to `plain`; `store_id` lets the accounts service create the hosted twin of a local store under the same id (refused if that id is already open) |
| `vaultAppend { store_id, doc_id, blob, part? }` | editor | appends, answers `{ seq, first_seq?, log_bytes?, snapshot_bytes? }`; notifies subscribers with `StoreChangeKind::VaultAppended { doc_id, seq, part? }` and the blob in `update` |
| `vaultFetch { store_id, doc_id, after_seq }` | reader | `{ snapshot: Option<{ seq, blob, part? }>, snapshot_parts: [...], updates: [{ seq, blob, part? }], head }`: the snapshot if its seq is greater than `after_seq`, then every update after `max(after_seq, snapshot.seq)` |
| `vaultSnapshot { store_id, doc_id, upto_seq, blob, covers_prefix, part? }` | editor | stores the snapshot; the server may drop updates with seq ≤ `upto_seq`; refused if `upto_seq` > head |
| `vaultListDocs { store_id }` | reader | `{ docs: [{ doc_id, head, snapshot_seq }], epoch?, parts }` |

`subscribeStoreChanges` on a vault store delivers `VaultAppended` notifications with the
blob so a live client never re-fetches. Blobs travel base64url in JSON. Limits (runaway
guards only since 0.26.1): one blob at most 256 MiB; a document's log at most 1 GiB before
a snapshot is required (append answers `-32006 snapshot_required`, and the link snapshots
and sends again). Every limit applies per part.

**Sizes and parts (added 2026-11-18, docs/SYNC_LIMITS_CONTRACT.md).** `vaultAppend`
answers `log_bytes` and `snapshot_bytes`, and a client snapshots a document when its log
has grown past twice its snapshot and at least 1 MiB, besides every 200 appends
(`pimble_rpc::vault::snapshot_due_by`; the same `applied_through` rule). `vaultListDocs`
answers `parts: true` from a server that takes parts; a client sends parts only to one
that says so. `part: { index, count, group }` on `vaultAppend`/`vaultSnapshot` sends one
part, in order (part 0 starts or restarts the group). The server holds parts aside in
memory: an append's land, when the last arrives, as consecutive log entries each marked
with its part (the answer's `seq` is the last, `first_seq` the first, and a part before
the last answers `seq: 0`), announced one notification a part; a snapshot's replace the
held snapshot only when the last arrives. A part of a group the server does not hold
(it restarted, or a part came out of order) is refused with "send the group again from
its first part". `vaultFetch` returns a snapshot in parts as its first part in `snapshot`
and the rest in `snapshot_parts`, and starts a range that would begin inside a group at
the group's first part. A reader applies a group only once it holds every part
(`pimble_rpc::vault::fetched_units`, `PartBuffer`).

## Accounts service endpoints (C)

| Method and path | Auth | Behaviour |
| --- | --- | --- |
| `GET /api/v1/kdf?email=` | none | `{ salt, m_cost, t_cost, p_cost }`, decoy for unknown emails |
| `POST /api/v1/signup` | none | body adds `auth_key`, `kdf: { salt, m_cost, t_cost, p_cost }`, `public_keys: { encryption, signing }`, `account_key_blob`, `recovery_salt`, `recovery_key_blob`; `password` is gone |
| `POST /api/v1/login { email, auth_key }` | none | as today otherwise |
| `GET /api/v1/me/keys` | session | `{ public_keys, kdf, account_key_blob }` (never the recovery blob) |
| `POST /api/v1/recover { email, recovery_code_auth }` | none | out of scope for this phase beyond storing the blob; returns 501 |
| `GET /api/v1/users/lookup?email=` | session | `{ id, public_keys }` for a verified user, 404 otherwise; rate limited |
| `POST /api/v1/stores { name, kind, store_id? }` | session | creates the hosted store with that kind and, when given, that id (the Pimble server's new `store_id` parameter) |
| `GET /api/v1/stores/{id}/keys` | any grant | the caller's envelopes for that store |
| `PUT /api/v1/stores/{id}/keys { envelopes: [{ user_id, key_id, envelope }] }` | owner or editor of the store for their own user; owner for others | upserts envelopes; each envelope's signature must verify against the caller's public signing key |

Signup's verification flow is unchanged. The web app owns the account pages now (below),
so the accounts service redirects verification outcomes to `/app/login?verified=1` and the
error variants likewise.

## Desktop (E, after B): sign-in and the encrypting link

Local-server RPCs, Service-only, called by the app: `cloudSignIn { url, email, password }`
(derive keys, log in, fetch and unwrap the account keys, persist session and keys),
`cloudSignOut`, `cloudStatus` → `{ signed_in, email, url }`, `cloudHostStore { store_id }`
(create the hosted vault twin under the same id, generate the store key, wrap it to self,
`PUT …/keys`, link with `AuthMethod::CloudSession`), `cloudListHostedStores`,
`cloudAddHostedStore { store_id }` (fetch envelopes, unwrap, create the local store empty,
link). `AuthMethod::CloudSession { url, session }` is a new variant: the link mints a JWT
through `POST /api/v1/token` before every connect.

**Snapshot rule (added 2026-09-17).** `vaultSnapshot` deletes every log entry at or below
`upto_seq`, so `upto_seq` must be a number the sender has read *through*: every entry
`1..=upto_seq` applied to the document the blob was made from (`pimble_rpc::VaultCursor`).
A sender's own latest append is not such a number: another device's append just below it
may still be in flight. The request carries `covers_prefix: true` to say so; the server
acknowledges and ignores one without it, and keeps the snapshot it holds over one that is
not newer. The same cursor is where a client fetches from after a reconnect.

`VaultLink` (`pimble-server/src/vault_link/`) replaces `SyncLink` for `mode: "vault"`:
at start `vaultListDocs`, then `vaultFetch` per document from its `last_seq`, decrypt, and
apply through `apply_edit`/`apply_store_update` with `client_id = "vault-link:<uuid>"`;
subscribe and apply `VaultAppended` blobs live; encrypt and `vaultAppend` every local update
whose source is not this link, remembering its own seqs to drop echoes; upload a snapshot
per document every 200 appended updates, or once its log outgrows twice its snapshot
(docs/SYNC_LIMITS_CONTRACT.md). Keys come from the keystore; a blob with an unknown key id
is logged and skipped, never fatal, and the document is listed as waiting with its reason
(`GetStoreSyncResponse::waiting`).

The app: "Account" in the menu with Sign in (URL, email, password), Sign out, status in the
status bar; store row menu "Host on Pimble Cloud…" and "Add hosted store…"; the sync badge
shows "encrypted" for vault links.

## Web app (A)

- Account pages inside the rinch web app: `/app/signup` (email, password twice, shows the
  recovery code once with a "I have saved it" confirmation), `/app/login` (with the
  verified/expired/invalid banners moved here), `/app/account` (stores, members, keys are
  not shown). The static site's signup, login and account pages become redirects to
  these. The web app derives keys with `pimble-crypto` compiled to wasm.
- After login the app holds the unwrapped account keys and store keys in memory only
  (never storage); a reload asks for the password again.
- Vault client: for each hosted vault store, fetch the `tree` document, decrypt, and hold a
  `pimble_crdt::StoreDocument` in the browser (the crate builds for wasm); the tree UI
  reads it instead of calling `getChildren`; tree edits apply locally and are appended
  encrypted. Node content: fetch, decrypt, feed the collab session; outbound updates are
  encrypted and appended. `VaultAppended` notifications are decrypted and applied. Plain
  stores keep the existing RPC path.
- Search in the web app: client-side over decrypted titles and any loaded content. No
  server search for vault stores.
- **Endpoint-agnostic (Joe, 2026-09-15: the browser must also be a client for relayed
  shares).** The vault client never assumes one server: every store it opens carries its
  own RPC endpoint and token (`POST /api/v1/token` answers per-store `rpc_url`s in the
  relay phase; today all are the hosted server), and it holds one `PimbleClient` per
  endpoint. A relayed store is served by the owner's local server through the relay,
  which presents the plain local store as a vault: it encrypts the update stream on the
  way out with the share key and keeps a per-document sequence log so a late-joining
  client can `vaultFetch` from a point. Keys reach the browser through the same
  envelope path. Nothing in the web app's code may special-case "the" server.

## Phase 2a-2: account recovery, password change, new recovery code (added 2026-09-16)

Joe: "we're going to need account recovery / forgot password flows". Constraint: the
account keys are wrapped under the password KEK and under the recovery KEK only; the
server holds neither. So recovery needs the recovery code, and someone without it cannot
get their data back. The flows must say that plainly.

**Accounts service (C):**

| Method and path | Auth | Behaviour |
| --- | --- | --- |
| `POST /api/v1/recover/start { email }` | none | 202 always. For a verified account with key material, mail a recovery link `<PIMBLE_CLOUD_PUBLIC_URL>/app/recover?token=<t>` (32 random bytes, stored hashed, 1 hour, one use), through the same mailer and the same one-per-minute limit as verification. Subject "Recover your Pimble account". |
| `GET /api/v1/recover/{token}` | the token | `{ email, recovery_salt, recovery_kdf: { m_cost, t_cost, p_cost }, recovery_key_blob, public_keys }`. This is the only place the recovery blob is ever served, and only to the holder of an emailed token. Unknown or expired: 404 `{ error: "recovery_invalid" }`. |
| `POST /api/v1/recover/{token}/complete { auth_key, kdf, account_key_blob, recovery_salt, recovery_key_blob }` | the token | Replaces the password hash (of `auth_key`), kdf, account key blob and the recovery material (the client rotated the code); consumes the token; ends every session (in the same update, then deletes their rows); answers `{ user }` and starts no session. The public keys are unchanged, so every store envelope stays valid. |
| `POST /api/v1/me/password { current_auth_key, auth_key, kdf, account_key_blob }` | session | Verifies `current_auth_key` like login (a wrong one is 401 `wrong_current_password`); replaces the password material and signs out every other session of the account in the same update; the session that asked stays signed in (Joe, 2026-11-25: "Sign out the others"; docs/ONE_CODEBASE_CONTRACT.md "Built: wave 5, part 4"). A JWT minted before the change stays valid until it expires (Pimble servers keep no session state; no JWT revocation). |
| `POST /api/v1/me/recovery-code { current_auth_key, recovery_salt, recovery_key_blob }` | session | Verifies `current_auth_key` as `/me/password` does (a wrong or missing one is 401 `wrong_current_password` and changes nothing), then replaces the recovery material (a new code the client generated while holding the keys) and mails the account that its code changed (Joe, 2026-11-25: "Password and an email"). |
| `POST /api/v1/recover/{token}/delete-account` | the token | For people without the code: deletes the user, sessions, grants, key grants; hosted stores the user solely owned are marked `deleted` (the vault data is wiped in a later phase, noted). 200 `{}`. |

**Every change of an account's recovery code is mailed** (Joe, 2026-11-25), through the same
mailer: a new code and a completed recovery, which sets one. Subject "Your Pimble recovery code
was changed"; it says the old code no longer recovers the account, that there is nothing to do
for whoever made the change, and what to do otherwise (sign in, change the password, which
signs out the others, make a new code; or, signed out for good, delete the account from the
forgotten-password link). It carries no secret: no code, no token, only the account page's
address. A failed send is logged and the change stands.

**One write per account at a time** (2026-11-25, `AppState::account_locks`,
`crates/pimble-cloud/src/locks.rs`). The managed RhypeDB has no transaction across a read and
a write, so `/me/password`, `/me/recovery-code`, `/recover/{token}/complete` and
`/recover/{token}/delete-account` take the account's lock and read the user (and, for the
session routes, the session) again inside it. A session route whose session ended while it
waited, or whose account's password hash changed since its request was judged, writes nothing
and answers 409 in a sentence ("... so nothing was changed. Sign in again and try again.", or
"... Sign in with the new password and try again."). The new session epoch is
`max(stored + 1, now in ms)` from the user read under the lock, so it never goes back. A
recovery's token is looked up again under the lock, so a token a racing recovery used is
refused. The service is one process (docs/DEPLOY.md), so the lock in its memory is enough.

`POST /recover` (501) is removed. Rate limits and no-enumeration as elsewhere. Tests: the
full flow with `LogMailer` (start, GET, complete with keys rotated by real `pimble-crypto`,
old password refused, new password accepted, store keys still unwrap, sessions gone), an
expired token, a reused token, password change with a wrong current key refused,
recovery-code replacement, delete-account.

**Web app (A):**

- `/app/login`: "Forgot your password?" link to `/app/forgot`: email field, always
  "If that address has an account, we sent a link", plus the plain sentence "Recovery needs
  the recovery code you saved at signup. Without it, the notes in your account cannot be
  decrypted by anyone, including us."
- `/app/recover?token=`: fetches the recovery material; asks for the recovery code and a
  new password twice; on submit derives the recovery KEK (`derive_recovery_kek` with the
  served salt), unwraps the account keys (a wrong code fails locally, no request), derives
  new password keys with a fresh `KdfParams`, re-wraps, generates a new recovery code and
  wraps under it, calls complete, then shows the new recovery code once with the same
  "I have saved it" confirmation, then goes to `/app/login?recovered=1` ("Your password
  is set. Sign in."). A link "I don't have my recovery code" explains the consequence and
  offers "Delete this account and everything in it" with a typed confirmation.
- `/app/account`: "Change password" (current, new twice; re-wrap; on success the session
  stays) and "Generate a new recovery code" (shows it once, confirmation, then replaces).
- Verify end to end in headless Chrome with `LogMailer` links against the real stack.

## Ownership

| Who | Scope (no one edits another's files) |
| --- | --- |
| PM | this file, skeletons (`pimble-crypto` API, `Store.kind`, vault RPC types and stub handlers), root `Cargo.toml`, `CLAUDE.md`, `docs/NEXT_SESSION.md`, `site/` link changes, commits |
| K | `crates/pimble-crypto` implementation and tests (native and wasm) |
| B | `crates/pimble-server` vault storage, handler methods, authorization, `createStore` kind and id; `crates/pimble-cli` (`create-store --kind vault --id`, `vault-*` commands); `crates/pimble-server/tests/vault.rs` |
| C | `crates/pimble-cloud`: everything under "Accounts service endpoints", the schema, tests |
| A | `web/` and `crates/pimble-app` (web only): account pages, crypto in the browser, the vault client |
| E (after B lands) | `crates/pimble-server/src/{vault_link,keystore,cloud}.rs`, the desktop sign-in commands and UI in `crates/pimble-app` (native), `pimble-core::AuthMethod::CloudSession`, `pimble-client` wrappers for the vault RPCs if A has not added them |

`pimble-client` wrappers for the five vault RPCs are added by whichever of A or B needs
them first, in `crates/pimble-client/src/client.rs`, kept to thin pass-throughs; the other
agent waits for them rather than duplicating.

## Verification

- K: round trips for every primitive, known-answer tests for HKDF and XChaCha20-Poly1305
  from the RFC vectors, tampering detection, wrong-key failure, envelope signature
  verification, `cargo test -p pimble-crypto` natively and `cargo check --target
  wasm32-unknown-unknown`.
- B: log and snapshot round trip through the RPCs, fetch semantics around a snapshot,
  reader versus editor, `encrypted_store` on plain RPCs, `snapshot_required`, subscription
  delivery of `VaultAppended`, `createStore` with a chosen id, survival across close and
  reopen, all against a real server as `tests/sync.rs` does.
- C: signup with keys, kdf decoy, login with `auth_key`, `me/keys`, lookup, key envelopes
  put and get with signature verification, store creation with a chosen id and kind, all
  the existing verification tests still passing, against a real rhypedb-server.
- A: the web app signing up, showing the recovery code, logging in, opening a vault store
  seeded by B's tests or a script, editing, and a second tab seeing the edit; a wrong
  password fails locally without a request.
- PM: the four-process stack in the browser end to end, as for phase 1.
